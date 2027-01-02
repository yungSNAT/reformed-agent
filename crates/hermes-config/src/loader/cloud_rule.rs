// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fmt::Display;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::config_files::CONFIG_FILES;
use super::{
    read_config_document, skip_byte_order_mark, try_load_managed_config_overlay,
    user_config_ignored, MANAGED_SCOPE_ENV,
};
use crate::managed_policy::schema::NoDupJson;
use crate::safety::section_allows_cloud;

/// Whether the settings files under `home`, and the managed ones, all let a model call leave this
/// computer. One that forbids it holds, whatever a file above it says.
///
/// # Errors
///
/// Fails when a file or the managed folder cannot be read, or a rule is not one. Make no call then.
pub fn files_allow_cloud(home: &Path) -> Result<bool, String> {
    check_managed_folder()?;
    let managed = try_load_managed_config_overlay()?;
    let mut allowed = managed.map_or(Ok(true), |(root, _)| root_allows_cloud(&root))?;
    if !user_config_ignored() {
        for name in CONFIG_FILES {
            allowed &= root_allows_cloud(&read_root(&home.join(name))?)?;
        }
    }
    Ok(allowed)
}

/// Fails when `HERMES_MANAGED_DIR` names something other than a folder, or a folder that may exist
/// but cannot be examined. The loader goes on without it, which would drop its rule without a word.
fn check_managed_folder() -> Result<(), String> {
    let Some(dir) = std::env::var_os(MANAGED_SCOPE_ENV).filter(|dir| !dir.is_empty()) else {
        return Ok(());
    };
    let dir = PathBuf::from(dir);
    match std::fs::metadata(&dir) {
        Ok(found) if !found.is_dir() => Err(format!(
            "HERMES_MANAGED_DIR must name a folder, and {} is not one",
            dir.display()
        )),
        // Windows gives a server that cannot be reached the kind `NotFound` too, so this goes by
        // the codes: 2 is a missing file on every system, and 3 a missing folder on Windows.
        Err(err) if !matches!(err.raw_os_error(), Some(2 | 3)) => Err(format!(
            "Failed to read the managed settings folder {}: {err}",
            dir.display()
        )),
        _ => Ok(()),
    }
}

/// What the file at `path` says at its top level, as far as the rule needs it.
fn read_root(path: &Path) -> Result<Value, String> {
    let text = read_config_document(path)?.unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    let unreadable = |err: &dyn Display| format!("Failed to parse {}: {err}", path.display());
    let root: Value = if path
        .extension()
        .is_some_and(|extension| extension == "json")
    {
        serde_json::from_str::<NoDupJson>(&text)
            .and_then(|_| serde_json::from_str(&text))
            .map_err(|err| unreadable(&err))?
    } else {
        let mut root: serde_yaml::Value =
            serde_yaml::from_str(skip_byte_order_mark(&text)).map_err(|err| unreadable(&err))?;
        if let Some(root) = root.as_mapping_mut() {
            root.retain(|key, _| matches!(key.as_str(), Some("safety" | "<<")));
        }
        serde_yaml::from_value(root).map_err(|err| unreadable(&err))?
    };
    if root.is_object() || root.is_null() {
        Ok(root)
    } else {
        Err(unreadable(&"expected a mapping"))
    }
}

fn root_allows_cloud(root: &Value) -> Result<bool, String> {
    let section = root.get("safety");
    if merge_key_gives(root, "safety")
        || section.is_some_and(|section| merge_key_gives(section, "cloud_escalation"))
    {
        return Err(
            "safety.cloud_escalation cannot come from a merge key (<<): write it out under safety"
                .to_owned(),
        );
    }
    section_allows_cloud(section)
}

/// Whether `map` has `key` through a YAML merge key alone, which the loader does not follow.
fn merge_key_gives(map: &Value, key: &str) -> bool {
    let gives = |base: &Value| base.get(key).is_some() || merge_key_gives(base, key);
    map.get(key).is_none()
        && match map.get("<<") {
            Some(Value::Array(bases)) => bases.iter().any(gives),
            Some(base) => gives(base),
            None => false,
        }
}

#[cfg(test)]
#[path = "cloud_rule_tests.rs"]
mod tests;
