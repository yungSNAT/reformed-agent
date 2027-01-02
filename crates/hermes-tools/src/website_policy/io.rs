// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Bounded regular-file loaders for website policy config and shared
//! blocklist/allowlist files. A symlinked file is followed to its target,
//! which must then be a regular file within the size cap.

use std::path::{Path, PathBuf};

use crate::backends::memory_scope::read_regular_string_nofollow_bounded;

use super::{normalize_domain_rule, WebsiteBlockRule, WebsitePolicyError};

pub(super) const MAX_POLICY_FILE_BYTES: usize = 2 << 20;
/// Shared domain lists can be large (a hosts-style list runs to several
/// MiB), and one over the cap fails the whole policy rather than loading it.
pub(super) const MAX_SHARED_LIST_BYTES: usize = 64 << 20;

/// Reads `path` through any symlinks (a dotfiles-style linked
/// `config.yaml` is supported) and refuses a target that is not a regular
/// file or is over `max_bytes`. `Ok(None)` when the target is absent.
fn read_linked_regular_file(path: &Path, max_bytes: usize) -> Result<Option<String>, String> {
    let target = hermes_config::resolve_symlink_target(path);
    read_regular_string_nofollow_bounded(&target, max_bytes).map_err(|e| e.to_string())
}

pub(super) fn read_user_config_yaml(
    path: &Path,
) -> Result<Option<(String, serde_yaml::Value)>, WebsitePolicyError> {
    let Some(raw) = read_linked_regular_file(path, MAX_POLICY_FILE_BYTES)
        .map_err(|e| WebsitePolicyError::new(format!("Failed to read config YAML: {e}")))?
    else {
        return Ok(None);
    };
    let raw = hermes_config::loader::skip_byte_order_mark(&raw).to_string();
    let root: serde_yaml::Value = serde_yaml::from_str(&raw)
        .map_err(|e| WebsitePolicyError::new(format!("Invalid config YAML: {e}")))?;
    if !root.is_mapping() {
        return Err(WebsitePolicyError::new("config root must be a mapping"));
    }
    Ok(Some((raw, root)))
}

/// Adds the rules from each shared list file. A missing file is skipped,
/// as before; any other failure (not a regular file, over the cap,
/// unreadable) is an error, so callers fail closed instead of dropping the
/// list's domains.
pub(super) fn load_shared_domain_rules(
    key: &str,
    shared_files: &[serde_yaml::Value],
    rules: &mut Vec<WebsiteBlockRule>,
) -> Result<(), WebsitePolicyError> {
    for shared in shared_files {
        let Some(path) = shared.as_str().map(PathBuf::from) else {
            continue;
        };
        let raw = read_linked_regular_file(&path, MAX_SHARED_LIST_BYTES).map_err(|e| {
            WebsitePolicyError::new(format!(
                "Failed to read security.{key}.shared_files entry '{}': {e}",
                path.display()
            ))
        })?;
        let Some(raw) = raw else {
            tracing::warn!("Skipping missing {key} {}", path.display());
            continue;
        };
        for line in raw.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(rule) = normalize_domain_rule(line) {
                rules.push(WebsiteBlockRule { pattern: rule });
            }
        }
    }
    Ok(())
}
