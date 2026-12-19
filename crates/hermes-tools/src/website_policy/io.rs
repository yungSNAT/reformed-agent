//! Bounded no-follow regular-file loaders for website policy config and
//! shared blocklist/allowlist files.

use std::path::{Path, PathBuf};

use crate::backends::memory_scope::read_regular_string_nofollow_bounded;

use super::{normalize_domain_rule, WebsiteBlockRule, WebsitePolicyError};

pub(super) const MAX_POLICY_FILE_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn read_user_config_yaml(
    path: &Path,
) -> Result<Option<(String, serde_yaml::Value)>, WebsitePolicyError> {
    let Some(raw) = read_regular_string_nofollow_bounded(path, MAX_POLICY_FILE_BYTES)
        .map_err(|e| WebsitePolicyError::new(format!("Failed to read config YAML: {e}")))?
    else {
        return Ok(None);
    };
    let root: serde_yaml::Value = serde_yaml::from_str(&raw)
        .map_err(|e| WebsitePolicyError::new(format!("Invalid config YAML: {e}")))?;
    if !root.is_mapping() {
        return Err(WebsitePolicyError::new("config root must be a mapping"));
    }
    Ok(Some((raw, root)))
}

pub(super) fn load_shared_domain_rules(
    key: &str,
    shared_files: &[serde_yaml::Value],
    rules: &mut Vec<WebsiteBlockRule>,
) {
    for shared in shared_files {
        let Some(path) = shared.as_str().map(PathBuf::from) else {
            continue;
        };
        match read_regular_string_nofollow_bounded(&path, MAX_POLICY_FILE_BYTES) {
            Ok(Some(raw)) => {
                for line in raw.lines() {
                    let line = line.split('#').next().unwrap_or("").trim();
                    if let Some(rule) = normalize_domain_rule(line) {
                        rules.push(WebsiteBlockRule { pattern: rule });
                    }
                }
            }
            Ok(None) => {
                tracing::warn!("Skipping missing {key} {}", path.display());
            }
            Err(err) => {
                tracing::warn!("Skipping unreadable {key} {}: {err}", path.display());
            }
        }
    }
}
