// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Protects `security.tool_guard` inside agent configuration files from
//! file-tool writes, patches, moves and deletes whilst leaving other settings
//! in those files writable (upstream #45947).

use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use hermes_config::tool_guard::raw_tool_guard;
use hermes_core::ToolError;

use super::{
    account_homes, expand_home, local_write_path, path_forms, profile_homes, root_forms, store_key,
};

const AGENT_CONFIG_NAMES: &[&str] = &["config.yaml", "cli-config.yaml", "gateway.json"];
const MAX_CONFIG_GUARD_BYTES: usize = 1_048_576;

struct AgentHomes {
    roots: Vec<PathBuf>,
    profile_parents: Vec<PathBuf>,
    existing_homes: Vec<PathBuf>,
    unlisted: bool,
}

fn is_agent_config_name(component: &OsStr) -> bool {
    component
        .to_str()
        .is_some_and(|name| AGENT_CONFIG_NAMES.contains(&name))
}

#[cfg(any(windows, test))]
fn config_key_for(path: &Path, windows: bool) -> PathBuf {
    if !windows {
        return store_key(path);
    }
    let raw = path.to_string_lossy();
    let unc_folded;
    let input = if raw
        .as_bytes()
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(br"\\?\UNC\"))
    {
        unc_folded = PathBuf::from(format!(r"\\{}", &raw[8..]));
        unc_folded.as_path()
    } else {
        path
    };
    let mapped = hermes_config::canonical_local_io_path_for(input, true);
    let text = mapped.to_string_lossy();
    let stripped = text
        .strip_prefix(r"\\?\")
        .filter(|rest| {
            matches!(
                rest.as_bytes(),
                [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
            )
        })
        .unwrap_or(&text);
    #[cfg(windows)]
    let normalized = PathBuf::from(stripped);
    #[cfg(not(windows))]
    let normalized = PathBuf::from(stripped.replace('\\', "/"));
    store_key(&normalized)
        .components()
        .map(|component| match component {
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                let trimmed = text.trim_end_matches(['.', ' ']);
                let clean = if trimmed.is_empty() {
                    text.as_ref()
                } else {
                    trimmed
                };
                PathBuf::from(clean)
            }
            other => PathBuf::from(other.as_os_str()),
        })
        .collect()
}

fn config_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        config_key_for(path, true)
    }
    #[cfg(not(windows))]
    {
        store_key(path)
    }
}

fn matches_root_config(form_key: &Path, root_key: &Path) -> bool {
    let Ok(rel) = form_key.strip_prefix(root_key) else {
        return false;
    };
    let mut parts = rel.components();
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None, None, None) => is_agent_config_name(name),
        (
            Some(Component::Normal(profiles)),
            Some(Component::Normal(_)),
            Some(Component::Normal(name)),
            None,
        ) => profiles == "profiles" && is_agent_config_name(name),
        _ => false,
    }
}

fn matches_profile_parent_config(form_key: &Path, parent_key: &Path) -> bool {
    let Ok(rel) = form_key.strip_prefix(parent_key) else {
        return false;
    };
    let mut parts = rel.components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Component::Normal(_)), Some(Component::Normal(name)), None) => {
            is_agent_config_name(name)
        }
        _ => false,
    }
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn collect_agent_homes(
    home: Option<&Path>,
    hermes_home: Option<&Path>,
) -> std::io::Result<AgentHomes> {
    let mut out = AgentHomes {
        roots: Vec::new(),
        profile_parents: Vec::new(),
        existing_homes: Vec::new(),
        unlisted: false,
    };
    if let Some(hermes_home) = hermes_home {
        push_unique(&mut out.roots, hermes_home.to_path_buf());
        if let Some(parent) = hermes_home
            .parent()
            .filter(|p| p.file_name() == Some(OsStr::new("profiles")))
        {
            push_unique(&mut out.profile_parents, parent.to_path_buf());
            if let Some(root) = parent.parent().filter(|p| !p.as_os_str().is_empty()) {
                push_unique(&mut out.roots, root.to_path_buf());
            }
        }
        let (homes, missing) = profile_homes(hermes_home);
        out.unlisted |= missing.is_some();
        for found in homes {
            push_unique(&mut out.existing_homes, found);
        }
    }
    if let Some(home) = home {
        for previous in hermes_config::paths::protected_agent_config_homes(home)? {
            push_unique(&mut out.roots, previous.clone());
            let (homes, missing) = profile_homes(&previous);
            out.unlisted |= missing.is_some();
            for found in homes {
                push_unique(&mut out.existing_homes, found);
            }
        }
    }
    Ok(out)
}

fn matches_any_root(form_keys: &[PathBuf; 2], candidate: &Path) -> bool {
    root_forms(candidate).into_iter().any(|rf| {
        let rf_key = config_key(&rf);
        form_keys.iter().any(|fk| fk == &rf_key)
    })
}

fn matches_existing_config(
    form_keys: &[PathBuf; 2],
    target_path: &Path,
    existing_homes: &[PathBuf],
    managed_dir: Option<&Path>,
) -> bool {
    let mut configs: Vec<PathBuf> = existing_homes
        .iter()
        .flat_map(|dir| AGENT_CONFIG_NAMES.iter().map(move |name| dir.join(name)))
        .collect();
    if let Some(dir) = managed_dir {
        configs.push(dir.join("config.yaml"));
    }
    let target_id = hermes_config::file_identity(target_path);
    for cfg in configs {
        if matches_any_root(form_keys, &cfg) {
            return true;
        }
        let linked = hermes_config::resolve_symlink_target(&cfg);
        if linked != cfg && matches_any_root(form_keys, &linked) {
            return true;
        }
        if let Some(tid) = target_id {
            if hermes_config::file_identity(&cfg).is_some_and(|id| id.same_file(&tid)) {
                return true;
            }
        }
    }
    false
}

fn is_agent_config_file_with_roots(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    managed_dir: Option<&Path>,
) -> Result<bool, String> {
    let expanded =
        expand_home(path, home).ok_or_else(|| "path expands another user's home".to_string())?;
    let forms = path_forms(&expanded).ok_or_else(|| "path could not be resolved".to_string())?;
    let form_keys = forms.each_ref().map(|form| config_key(form));
    let homes = collect_agent_homes(home, hermes_home).map_err(|e| format!("agent homes: {e}"))?;

    for root in &homes.roots {
        for rf in root_forms(root) {
            let rf_key = config_key(&rf);
            if form_keys.iter().any(|fk| matches_root_config(fk, &rf_key)) {
                return Ok(true);
            }
        }
    }
    for parent in &homes.profile_parents {
        for pf in root_forms(parent) {
            let pf_key = config_key(&pf);
            if form_keys
                .iter()
                .any(|fk| matches_profile_parent_config(fk, &pf_key))
            {
                return Ok(true);
            }
        }
    }
    if matches_existing_config(&form_keys, &forms[1], &homes.existing_homes, managed_dir) {
        return Ok(true);
    }
    if homes.unlisted {
        return Err("profiles directory could not be listed".into());
    }
    Ok(false)
}

fn validate_tool_guard_unchanged(
    path: &Path,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<(), ToolError> {
    if after.is_some_and(|text| text.len() > MAX_CONFIG_GUARD_BYTES) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: '{}' exceeds the config size limit",
            path.display()
        )));
    }
    let parse_err = |stage: &str, e: String| {
        ToolError::ExecutionFailed(format!("Write denied: '{}' {stage} {e}", path.display()))
    };
    let before_guard = before
        .map(raw_tool_guard)
        .transpose()
        .map_err(|e| parse_err("existing", e))?
        .flatten();
    let after_guard = after
        .map(raw_tool_guard)
        .transpose()
        .map_err(|e| parse_err("new", e))?
        .flatten();
    if before_guard != after_guard {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: '{}' cannot modify 'security.tool_guard'",
            path.display()
        )));
    }
    Ok(())
}

fn matching_current_agent_config_file(path: &Path) -> Result<Option<PathBuf>, ToolError> {
    let deny = |e: String| {
        ToolError::ExecutionFailed(format!(
            "Write denied: '{}' could not be verified ({e})",
            path.display()
        ))
    };
    let resolved = local_write_path(path).ok_or_else(|| deny("unresolved home".into()))?;
    let (account, selected) = account_homes();
    if let Some(sel) = selected {
        if is_agent_config_file_with_roots(&resolved, Some(&sel), None, None).map_err(deny)? {
            return Ok(Some(resolved));
        }
    }
    let hermes = hermes_config::hermes_home();
    let managed = hermes_config::managed_scope_dir();
    if is_agent_config_file_with_roots(
        &resolved,
        account.as_deref(),
        Some(&hermes),
        managed.as_deref(),
    )
    .map_err(deny)?
    {
        Ok(Some(resolved))
    } else {
        Ok(None)
    }
}

fn read_existing_config_bounded(
    resolved: &Path,
    display_path: &Path,
) -> Result<Option<String>, ToolError> {
    let deny = |why: String| {
        ToolError::ExecutionFailed(format!("Write denied: '{}' {why}", display_path.display()))
    };
    match std::fs::symlink_metadata(resolved) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(deny(format!("could not be inspected ({e})"))),
        Ok(_) => {}
    }
    let (file, _) = hermes_config::open_regular_file_no_follow(resolved, display_path)
        .map_err(|e| deny(format!("could not be opened ({e})")))?;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_GUARD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| deny(format!("could not be read ({e})")))?;
    if bytes.len() > MAX_CONFIG_GUARD_BYTES {
        return Err(deny("exceeds the config size limit".into()));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| deny(format!("is not valid UTF-8 ({e})")))
}

/// Refuses whole-file writes, edits, moves or deletes that change or corrupt
/// `security.tool_guard` in any active, historical, sibling-profile or managed
/// agent configuration file.
pub(crate) fn check_agent_config_write(
    path: &Path,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<(), ToolError> {
    if matching_current_agent_config_file(path)?.is_some() {
        validate_tool_guard_unchanged(path, before, after)
    } else {
        Ok(())
    }
}

/// Reads the existing regular file on disk without following leaf symlinks
/// (bounded) when `path` targets an agent config file, and enforces
/// [`validate_tool_guard_unchanged`].
pub(super) fn check_agent_config_write_on_disk(
    path: &Path,
    after: Option<&str>,
) -> Result<(), ToolError> {
    let Some(resolved) = matching_current_agent_config_file(path)? else {
        return Ok(());
    };
    let before = read_existing_config_bounded(&resolved, path)?;
    validate_tool_guard_unchanged(path, before.as_deref(), after)
}

#[cfg(test)]
pub(crate) fn check_agent_config_write_with_roots(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    managed_dir: Option<&Path>,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<(), ToolError> {
    let is_cfg =
        is_agent_config_file_with_roots(path, home, hermes_home, managed_dir).map_err(|e| {
            ToolError::ExecutionFailed(format!("Write denied: '{}' ({e})", path.display()))
        })?;
    if is_cfg {
        validate_tool_guard_unchanged(path, before, after)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
