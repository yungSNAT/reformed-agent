//! Serialise profile edits across processes, including those using a symlink.
use super::{
    atomic_write_bytes_no_follow, check_no_follow_leaf, create_temp_file, editable_config,
    io_to_config_error, normalize_yaml_sequence_indent, open_regular_file_no_follow,
    read_regular_file_no_follow, resolve_credential_link_target, secure_config_file, target_parent,
    try_load_managed_config_overlay, user_config_ignored, validate_user_config_value,
    verify_no_follow_target, yaml_to_config_error, ConfigError, GatewayConfig, NoFollowRead,
};
use serde_yaml::Value;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod model;

const LOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// A rename replaces the YAML file, so lock its stable sibling instead. Never
/// unlink it on release: an existing waiter would hold the abandoned inode.
pub(super) struct Update<'a> {
    path: &'a Path,
    target: PathBuf,
    before: Option<NoFollowRead>,
    lock: File,
}

fn lock_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn lock_profile(target: &Path, timeout: Duration) -> Result<File, ConfigError> {
    let path = lock_path(target);
    if let Err(err) = create_temp_file(&path, &path, true) {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(io_to_config_error(err));
        }
    }
    let (file, identity) = open_regular_file_no_follow(&path, &path)?;
    if identity.links != 1 {
        return Err(ConfigError::ValidationError(
            "profile lock has multiple links".into(),
        ));
    }
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(ConfigError::MergeConflict(
                    "timed out waiting for profile lock".into(),
                ));
            }
            Err(TryLockError::Error(err)) => return Err(io_to_config_error(err)),
        }
    }
    check_no_follow_leaf(&path, Some(identity), true)?;
    Ok(file)
}

fn resolve_profile(path: &Path) -> Result<PathBuf, ConfigError> {
    let resolved = resolve_credential_link_target(path).map_err(io_to_config_error)?;
    let (_, target) = verify_no_follow_target(&resolved, None, false)?;
    Ok(target)
}

fn snapshot(target: &Path) -> Result<Option<NoFollowRead>, ConfigError> {
    if !target.try_exists().map_err(io_to_config_error)? {
        return Ok(None);
    }
    read_regular_file_no_follow(target).map(Some)
}

impl<'a> Update<'a> {
    pub(super) fn open(path: &'a Path) -> Result<(Self, Value), ConfigError> {
        fs::create_dir_all(target_parent(path)).map_err(io_to_config_error)?;
        let target = resolve_profile(path)?;
        let lock = lock_profile(&target, LOCK_TIMEOUT)?;
        let before = snapshot(&target)?;
        let text = before.as_ref().map_or("", |read| &read.content);
        let root = editable_config(path, text)?;
        Ok((
            Self {
                path,
                target,
                before,
                lock,
            },
            root,
        ))
    }

    pub(super) fn save(self, root: &Value, changed: bool) -> Result<(), ConfigError> {
        let (_, text) = encode(root, changed)?;
        self.replace(text.as_deref())
    }

    pub(super) fn replace(self, yaml: Option<&str>) -> Result<(), ConfigError> {
        let conflict = || {
            ConfigError::MergeConflict(format!("{} changed during the update", self.path.display()))
        };
        let lock_id = crate::file_identity_from_file(&self.lock).ok_or_else(conflict)?;
        check_no_follow_leaf(&lock_path(&self.target), Some(lock_id), true)?;
        if resolve_profile(self.path)? != self.target {
            return Err(conflict());
        }
        // Also catch in-place edits from programs that do not take the lock.
        // The handle stays open until the atomic writer's final identity check.
        let current = snapshot(&self.target)?;
        if current.as_ref().map(|r| (r.identity, &r.content))
            != self.before.as_ref().map(|r| (r.identity, &r.content))
        {
            return Err(conflict());
        }
        drop(current);
        if let Some(yaml) = yaml {
            atomic_write_bytes_no_follow(&self.target, yaml.as_bytes(), self.before)?;
        }
        secure_config_file(&self.target)
    }
}

/// Save a global model selection without serialising the effective settings.
/// Return the validated user settings for diagnostics about this exact edit.
pub fn persist_model_selection(path: &Path, selection: &str) -> Result<GatewayConfig, ConfigError> {
    let managed = model_policy()?;
    let result = save_selection(path, selection, managed.as_ref());
    // A gateway may keep a process default on a plain file error. That
    // fallback must never bypass a managed model or a changed policy.
    if matches!(result, Err(ConfigError::ParseError(_)))
        && (managed.as_ref().is_some_and(|m| m.get("model").is_some())
            || model_policy()? != managed)
    {
        return Err(ConfigError::ValidationError(
            "cannot verify the managed model after a profile error".into(),
        ));
    }
    result
}

fn save_selection(
    path: &Path,
    selection: &str,
    managed: Option<&serde_json::Value>,
) -> Result<GatewayConfig, ConfigError> {
    let provider = managed
        .and_then(|m| m.get("model"))
        .map(managed_provider)
        .transpose()?;
    let (update, mut root) = Update::open(path)?;
    let changed = model::select(&mut root, selection, provider)?;
    let (config, text) = encode(&root, changed)?;
    if model_policy()?.as_ref() != managed {
        return Err(ConfigError::MergeConflict(
            "managed settings changed during the update".into(),
        ));
    }
    update.replace(text.as_deref())?;
    Ok(config)
}

fn encode(root: &Value, changed: bool) -> Result<(GatewayConfig, Option<String>), ConfigError> {
    let config = validate_user_config_value(root)?;
    let text = if changed {
        let yaml = serde_yaml::to_string(root).map_err(yaml_to_config_error)?;
        Some(normalize_yaml_sequence_indent(&yaml))
    } else {
        None
    };
    Ok((config, text))
}

fn model_policy() -> Result<Option<serde_json::Value>, ConfigError> {
    if user_config_ignored() {
        return Err(ConfigError::ValidationError(
            "the user profile is disabled".into(),
        ));
    }
    try_load_managed_config_overlay()
        .map(|managed| managed.map(|(settings, _)| settings))
        .map_err(|_| ConfigError::ValidationError("cannot read managed settings".into()))
}

fn managed_provider(model: &serde_json::Value) -> Result<&str, ConfigError> {
    model
        .as_str()
        .and_then(|s| s.strip_suffix(':'))
        .filter(|s| !s.is_empty() && !s.contains(':'))
        .ok_or_else(|| ConfigError::ValidationError("the default model is managed".into()))
}

#[cfg(test)]
mod tests;
