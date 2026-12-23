use std::path::Path;

use serde_json::Value;

use super::config_files::CONFIG_FILES;
use super::{read_config_document, try_load_managed_config_overlay, user_config_ignored};
use crate::safety::section_allows_cloud;

/// Whether the settings files under `home`, and the managed ones, all let a model call leave this
/// computer. One that forbids it holds, whatever a file above it says.
///
/// # Errors
///
/// Fails when a file cannot be read or its rule is not one.
pub(super) fn files_allow_cloud(home: &Path) -> Result<bool, String> {
    let managed = try_load_managed_config_overlay()?;
    let mut allowed =
        section_allows_cloud(managed.as_ref().and_then(|(root, _)| root.get("safety")))?;
    if !user_config_ignored() {
        for name in CONFIG_FILES {
            allowed &= section_allows_cloud(safety_section(&home.join(name))?.as_ref())?;
        }
    }
    Ok(allowed)
}

fn safety_section(path: &Path) -> Result<Option<Value>, String> {
    let Some(text) = read_config_document(path)? else {
        return Ok(None);
    };
    let unreadable = |err: serde_yaml::Error| format!("Failed to parse {}: {err}", path.display());
    let root: serde_yaml::Value = serde_yaml::from_str(&text).map_err(unreadable)?;
    if !root.is_mapping() && !root.is_null() {
        return Err(format!(
            "Failed to parse {}: expected a YAML mapping",
            path.display()
        ));
    }
    root.get("safety")
        .map(|section| serde_yaml::from_value(section.clone()).map_err(unreadable))
        .transpose()
}
