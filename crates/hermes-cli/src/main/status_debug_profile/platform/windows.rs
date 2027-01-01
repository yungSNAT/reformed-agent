// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Non-Unix profile locking stub and pathname-based deletion fallback.

use std::path::{Path, PathBuf};

use hermes_core::AgentError;

use crate::profile_store::{
    active_profile_marker_path, cfg_err, confirm_profile_delete, io_err, load_profile_aliases,
    read_active_profile_name, resolve_profile_name, resolve_profile_yaml_path,
    save_profile_aliases, validate_delete_profile_component, ProfileAliases,
};

pub(crate) struct ProfileDirLock;

pub(crate) async fn lock_profiles_dir_if_exists(
    _profiles_dir: &Path,
) -> Result<Option<ProfileDirLock>, AgentError> {
    Ok(None)
}

async fn delete_profile_file(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    yes: bool,
) -> Result<Option<PathBuf>, AgentError> {
    let path = resolve_profile_yaml_path(profiles_dir, resolved).ok_or_else(|| {
        cfg_err(format!(
            "Profile '{requested}' not found (resolved to '{resolved}')"
        ))
    })?;
    let prompt = format!("Delete profile '{resolved}' ({})?", path.display());
    if !confirm_profile_delete(prompt, yes).await? {
        println!("Aborted.");
        return Ok(None);
    }
    tokio::fs::remove_file(&path)
        .await
        .map_err(|e| io_err("remove", &path, e))?;
    Ok(Some(path))
}

fn retain_aliases_on_delete(
    aliases_path: &Path,
    aliases: &mut ProfileAliases,
    resolved: &str,
) -> Result<(), AgentError> {
    let mut current = load_profile_aliases(aliases_path)?;
    current.retain(|_, target| target != resolved);
    save_profile_aliases(aliases_path, &current)?;
    *aliases = current;
    Ok(())
}

async fn clear_active_if_matches(profiles_dir: &Path, resolved: &str) {
    if read_active_profile_name(profiles_dir).as_deref() == Some(resolved) {
        let _ = tokio::fs::remove_file(active_profile_marker_path(profiles_dir)).await;
    }
}

/// Non-Unix profile delete action; uses pathname-based deletion without Unix dirfd locking.
pub(crate) async fn delete_profile_action(
    profiles_dir: &Path,
    aliases_path: &Path,
    aliases: &mut ProfileAliases,
    name: Option<&str>,
    yes: bool,
) -> Result<(), AgentError> {
    let requested =
        name.ok_or_else(|| cfg_err("Missing profile name. Usage: reformed profile delete <name>"))?;
    let _lock = lock_profiles_dir_if_exists(profiles_dir).await?;
    *aliases = load_profile_aliases(aliases_path)?;
    let resolved = resolve_profile_name(requested, aliases);
    validate_delete_profile_component(&resolved)?;
    let Some(display_path) = delete_profile_file(profiles_dir, requested, &resolved, yes).await?
    else {
        return Ok(());
    };
    retain_aliases_on_delete(aliases_path, aliases, &resolved)?;
    clear_active_if_matches(profiles_dir, &resolved).await;
    println!("Deleted profile '{resolved}' ({})", display_path.display());
    Ok(())
}
