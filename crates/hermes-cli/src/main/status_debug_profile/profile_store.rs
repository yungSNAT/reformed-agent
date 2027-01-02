// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Cross-platform profile paths, aliases, validation, and YAML helpers.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Component, Path, PathBuf};

use hermes_core::AgentError;
use serde_yaml::{Mapping, Number, Value as YamlValue};

use crate::{prompt_yes_no, Cli};

pub(crate) type ProfileAliases = BTreeMap<String, String>;

pub(crate) fn cli_config_dir(cli: &Cli) -> PathBuf {
    cli.config_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home)
}

pub(crate) fn io_err(op: &str, path: &Path, err: impl Display) -> AgentError {
    AgentError::Io(format!("{op} {}: {err}", path.display()))
}

pub(crate) fn cfg_err(msg: impl Into<String>) -> AgentError {
    AgentError::Config(msg.into())
}

pub(crate) fn profile_aliases_path(profiles_dir: &Path) -> PathBuf {
    profiles_dir.join("aliases.json")
}

pub(crate) fn active_profile_marker_path(profiles_dir: &Path) -> PathBuf {
    profiles_dir.join(".active_profile")
}

pub(crate) fn list_profile_stems(profiles_dir: &Path) -> Vec<String> {
    std::fs::read_dir(profiles_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "yaml" || e == "yml"))
                .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn load_profile_aliases(path: &Path) -> Result<ProfileAliases, AgentError> {
    if !path.exists() {
        return Ok(ProfileAliases::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| io_err("read", path, e))?;
    serde_json::from_str(&raw).map_err(|e| cfg_err(format!("parse {}: {e}", path.display())))
}

pub(crate) fn save_profile_aliases(
    path: &Path,
    aliases: &ProfileAliases,
) -> Result<(), AgentError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("mkdir", parent, e))?;
    }
    let raw = serde_json::to_string_pretty(aliases).map_err(|e| cfg_err(e.to_string()))?;
    hermes_config::atomic_write_bytes(path, raw.as_bytes()).map_err(|e| io_err("write", path, e))
}

pub(crate) fn resolve_profile_name(requested: &str, aliases: &ProfileAliases) -> String {
    let key = requested.trim();
    aliases.get(key).cloned().unwrap_or_else(|| key.to_owned())
}

pub(crate) fn profile_alias_label(aliases: &ProfileAliases, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let matching = aliases.iter().filter_map(|(a, t)| {
        let a = a.trim();
        (!a.is_empty() && t.trim() == target).then(|| a.to_owned())
    });
    let (self_named, custom): (Vec<_>, Vec<_>) = matching.partition(|a| a == target);
    let selected = if custom.is_empty() {
        self_named
    } else {
        custom
    };
    match selected.as_slice() {
        [] => None,
        [one] => Some(format!("alias: {one}")),
        many => Some(format!("aliases: {}", many.join(", "))),
    }
}

/// One plain filename: a path of exactly one normal component with no `\`, `:` or NUL.
pub(crate) fn validate_delete_profile_component(resolved: &str) -> Result<(), AgentError> {
    let mut parts = Path::new(resolved).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(name)), None) if name == resolved
    );
    if !single || resolved.contains(['\\', ':', '\0']) {
        return Err(cfg_err(format!(
            "Invalid profile name '{resolved}': must be a single filename without separators"
        )));
    }
    Ok(())
}

pub(crate) fn validate_profile_name(name: &str) -> Result<String, AgentError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(cfg_err("profile name cannot be empty"));
    }
    if matches!(trimmed, "." | "..") || trimmed.contains(['/', '\\']) {
        return Err(cfg_err(format!(
            "invalid profile name '{trimmed}': path separators are not allowed"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(cfg_err(format!(
            "invalid profile name '{trimmed}': use letters, numbers, '-', '_' or '.'"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn resolve_profile_yaml_path(profiles_dir: &Path, name: &str) -> Option<PathBuf> {
    ["yaml", "yml"]
        .into_iter()
        .map(|ext| profiles_dir.join(format!("{name}.{ext}")))
        .find(|path| path.exists())
}

pub(crate) fn read_active_profile_name(profiles_dir: &Path) -> Option<String> {
    std::fs::read_to_string(active_profile_marker_path(profiles_dir))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) fn write_active_profile_name(profiles_dir: &Path, name: &str) -> Result<(), AgentError> {
    let path = active_profile_marker_path(profiles_dir);
    std::fs::create_dir_all(profiles_dir).map_err(|e| io_err("mkdir", profiles_dir, e))?;
    hermes_config::atomic_write_bytes(&path, format!("{}\n", name.trim()).as_bytes())
        .map_err(|e| io_err("write", &path, e))
}

pub(crate) fn load_profile_yaml(path: &Path) -> Result<YamlValue, AgentError> {
    let raw = std::fs::read_to_string(path).map_err(|e| io_err("read", path, e))?;
    serde_yaml::from_str(&raw).map_err(|e| cfg_err(format!("parse {}: {e}", path.display())))
}

pub(crate) fn save_profile_yaml(path: &Path, value: &YamlValue) -> Result<(), AgentError> {
    let raw = serde_yaml::to_string(value).map_err(|e| cfg_err(e.to_string()))?;
    hermes_config::atomic_write_bytes(path, raw.as_bytes()).map_err(|e| io_err("write", path, e))
}

pub(crate) fn ystr(s: &str) -> YamlValue {
    YamlValue::String(s.to_owned())
}

pub(crate) fn build_created_yaml(
    name: &str,
    source: Option<YamlValue>,
    full: bool,
    no_skills: bool,
) -> YamlValue {
    let mut map = match source.as_ref().and_then(YamlValue::as_mapping) {
        Some(src) if full => src.clone(),
        Some(src) => ["model", "personality", "max_turns"]
            .into_iter()
            .filter_map(|k| src.get(ystr(k)).map(|v| (ystr(k), v.clone())))
            .collect(),
        None => Mapping::new(),
    };
    map.insert(ystr("name"), ystr(name));
    if no_skills {
        map.remove(ystr("skills"));
        map.remove(ystr("skill_overrides"));
    }
    map.entry(ystr("model"))
        .or_insert_with(|| ystr("openai:gpt-5.5"));
    map.entry(ystr("personality"))
        .or_insert_with(|| ystr("default"));
    map.entry(ystr("max_turns"))
        .or_insert_with(|| YamlValue::Number(Number::from(50u64)));
    YamlValue::Mapping(map)
}

pub(crate) fn apply_profile_to_config(disk: &mut hermes_config::GatewayConfig, value: &YamlValue) {
    let Some(map) = value.as_mapping() else {
        return;
    };
    if let Some(v) = map.get(ystr("model")).and_then(YamlValue::as_str) {
        disk.model = Some(v.to_owned());
    }
    if let Some(v) = map.get(ystr("personality")).and_then(YamlValue::as_str) {
        disk.personality = Some(v.to_owned());
    }
    if let Some(v) = map.get(ystr("max_turns")).and_then(YamlValue::as_u64) {
        disk.max_turns = v.min(u32::MAX as u64) as u32;
    }
}

pub(crate) async fn confirm_profile_delete(prompt: String, yes: bool) -> Result<bool, AgentError> {
    if yes {
        Ok(true)
    } else {
        prompt_yes_no(&prompt, false).await
    }
}
