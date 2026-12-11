use std::collections::{BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_agent::memory_manager::MemoryProviderPlugin;
use hermes_agent::memory_plugins::{
    byterover::ByteRoverPlugin, contextlattice::ContextLatticeMemoryPlugin,
    hindsight::HindsightPlugin, holographic::HolographicMemoryPlugin, honcho::HonchoMemoryPlugin,
    mem0::Mem0MemoryPlugin, openviking::OpenVikingMemoryPlugin, retaindb::RetainDbMemoryPlugin,
    supermemory::SupermemoryMemoryPlugin,
};

pub(super) const CLI_BACKUP_HERMES_PREFIX: &str = "hermes";
pub(super) const CLI_BACKUP_EXTERNAL_PREFIX: &str = "external";

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RestoreReport {
    pub(super) restored: usize,
    pub(super) restored_external: usize,
    pub(super) skipped_external: Vec<String>,
}

/// Resolved home-directory subtrees that `external/` archive members may write to.
/// Built from installed memory providers' `backup_paths()` before any member is unpacked,
/// so archive contents cannot widen the allowed roots.
#[derive(Debug, Clone)]
pub(super) struct ExternalRestoreRoots {
    home: Option<PathBuf>,
    hermes: Option<PathBuf>,
    roots: BTreeSet<PathBuf>,
}

impl ExternalRestoreRoots {
    pub(super) fn from_declared_paths(
        home_dir: &Path,
        hermes_dir: &Path,
        declared_paths: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let home = resolve_existing_prefix(home_dir);
        let hermes = resolve_existing_prefix(hermes_dir);
        let mut roots = BTreeSet::new();
        let Some(home_resolved) = home.as_deref() else {
            return Self {
                home,
                hermes,
                roots,
            };
        };
        for declared in declared_paths {
            if !declared.is_absolute() {
                continue;
            }
            let Some(resolved) = resolve_existing_prefix(&declared) else {
                continue;
            };
            // Strictly under home (never home itself: a provider may not claim all of $HOME),
            // and never inside HERMES_HOME.
            if !resolved.starts_with(home_resolved) || resolved == home_resolved {
                continue;
            }
            if hermes.as_deref().is_some_and(|h| resolved.starts_with(h)) {
                continue;
            }
            roots.insert(resolved);
        }
        Self {
            home,
            hermes,
            roots,
        }
    }

    /// Resolve `external/<rel>` at its actual destination folder and verify it stays strictly
    /// under both `home` and an installed memory provider's declared `backup_paths()` root,
    /// never inside `HERMES_HOME`, and never landing on an existing symlink leaf.
    pub(super) fn resolve(&self, rel: &Path, is_dir: bool) -> Option<PathBuf> {
        let home = self.home.as_deref()?;
        let target = resolve_confined_target(home, rel, is_dir)?;
        if self
            .hermes
            .as_deref()
            .is_some_and(|h| target.starts_with(h))
        {
            return None;
        }
        self.roots
            .iter()
            .any(|root| target.starts_with(root))
            .then_some(target)
    }
}

pub(super) fn backup_secret_like_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    matches!(name, ".env" | "auth.json" | "state.db")
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "env" | "json" | "conf"))
}

pub(super) fn safe_relative_archive_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Resolve symlinks along the deepest existing ancestor of `path` and re-attach the
/// non-existent tail, failing closed on dangling symlinks or unresolvable paths.
pub(super) fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut suffix = Vec::new();
    let mut cursor = path;
    loop {
        match std::fs::canonicalize(cursor) {
            Ok(mut resolved) => {
                for part in suffix.into_iter().rev() {
                    resolved.push(part);
                }
                return Some(resolved);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if std::fs::symlink_metadata(cursor).is_ok() {
                    return None;
                }
                suffix.push(cursor.file_name()?.to_os_string());
                cursor = cursor.parent()?;
            }
            Err(_) => return None,
        }
    }
}

fn resolve_confined_target(root_resolved: &Path, rel: &Path, is_dir: bool) -> Option<PathBuf> {
    let candidate = root_resolved.join(rel);
    let target = if is_dir {
        resolve_existing_prefix(&candidate)?
    } else {
        let parent = resolve_existing_prefix(candidate.parent()?)?;
        let resolved = parent.join(candidate.file_name()?);
        if std::fs::symlink_metadata(&resolved).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
        resolved
    };
    (target.starts_with(root_resolved) && target != root_resolved).then_some(target)
}

pub(super) fn backup_collect_regular_files(base: &Path) -> Vec<PathBuf> {
    let Ok(meta) = std::fs::symlink_metadata(base) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() {
        return Vec::new();
    }
    if meta.is_file() {
        return vec![base.to_path_buf()];
    }
    if !meta.is_dir() {
        return Vec::new();
    }

    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return files;
    };
    for (path, meta) in entries.flatten().filter_map(|entry| {
        let path = entry.path();
        std::fs::symlink_metadata(&path)
            .ok()
            .map(|meta| (path, meta))
    }) {
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            files.extend(backup_collect_regular_files(&path));
        } else if meta.is_file() {
            files.push(path);
        }
    }
    files
}

/// Archives `hermes_dir` as `hermes/`, leaving out `state-snapshots`: up to 20 local copies of
/// the home's state that `/backup snapshot` keeps, which would make each archive about 20 times
/// larger, and the archive is itself a copy of that state.
pub(super) fn append_home<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    hermes_dir: &Path,
) -> std::io::Result<()> {
    tar.append_dir(CLI_BACKUP_HERMES_PREFIX, hermes_dir)?;
    for entry in std::fs::read_dir(hermes_dir)? {
        let entry = entry?;
        if entry.file_name() == "state-snapshots" {
            continue;
        }
        let name = Path::new(CLI_BACKUP_HERMES_PREFIX).join(entry.file_name());
        match entry.path().is_dir() {
            true => tar.append_dir_all(&name, entry.path())?,
            false => tar.append_path_with_name(entry.path(), &name)?,
        }
    }
    Ok(())
}

/// Collect `backup_paths()` from every bundled memory provider installed in this binary,
/// not only currently active ones, so a fresh-machine import can still restore declared paths.
pub(super) fn installed_memory_provider_backup_paths() -> Vec<PathBuf> {
    let providers: [&dyn MemoryProviderPlugin; 9] = [
        &HonchoMemoryPlugin::new(),
        &ContextLatticeMemoryPlugin::new(),
        &HindsightPlugin::new(),
        &RetainDbMemoryPlugin::new(),
        &OpenVikingMemoryPlugin::new(),
        &ByteRoverPlugin::new(),
        &Mem0MemoryPlugin::new(),
        &SupermemoryMemoryPlugin::new(),
        &HolographicMemoryPlugin::new(),
    ];
    providers
        .into_iter()
        .flat_map(|provider| provider.backup_paths())
        .collect()
}

pub(super) fn collect_memory_provider_external_backup_files(
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let declared_paths: Vec<PathBuf> = hermes_agent::memory_plugins::discover_available_providers()
        .into_iter()
        .flat_map(|provider| provider.backup_paths())
        .collect();
    collect_external_backup_files_from_paths(declared_paths, hermes_dir, home_dir)
}

pub(super) fn resolve_external_backup_entry(
    file: &Path,
    home_resolved: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let file_resolved = file.canonicalize().ok()?;
    if !seen.insert(file_resolved.clone()) {
        return None;
    }
    let rel_to_home = file_resolved.strip_prefix(home_resolved).ok()?;
    let mut archive_path = PathBuf::from(CLI_BACKUP_EXTERNAL_PREFIX);
    archive_path.push(rel_to_home);
    Some((file_resolved, archive_path))
}

pub(super) fn collect_external_backup_files_from_paths(
    declared_paths: impl IntoIterator<Item = PathBuf>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let Ok(home_resolved) = home_dir.canonicalize() else {
        return Vec::new();
    };
    let hermes_resolved = hermes_dir.canonicalize().ok();
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for declared in declared_paths {
        if !declared.is_absolute() {
            continue;
        }
        let Ok(resolved) = declared.canonicalize() else {
            continue;
        };
        if !resolved.starts_with(&home_resolved) || resolved == home_resolved {
            continue;
        }
        if hermes_resolved
            .as_ref()
            .is_some_and(|hermes| resolved.starts_with(hermes))
        {
            continue;
        }
        for file in backup_collect_regular_files(&resolved) {
            if let Some(entry) = resolve_external_backup_entry(&file, &home_resolved, &mut seen) {
                out.push(entry);
            }
        }
    }

    out
}

fn is_admissions_member(path: &Path) -> bool {
    path.to_str()
        .is_some_and(hermes_desktop_gateway::chat::is_admissions_file)
}

pub(super) fn restore_archive_entry_target(
    member: &Path,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    is_dir: bool,
) -> Option<(PathBuf, bool)> {
    let safe = safe_relative_archive_path(member)?;
    let mut components = safe.components();
    let first = components.next()?.as_os_str().to_string_lossy().to_string();
    let rel = components.as_path();
    if rel.as_os_str().is_empty() {
        return None;
    }
    if first == CLI_BACKUP_EXTERNAL_PREFIX {
        return external_roots
            .resolve(rel, is_dir)
            .map(|target| (target, true));
    }
    let hermes_rel = if first == CLI_BACKUP_HERMES_PREFIX {
        rel
    } else {
        safe.as_path()
    };
    if is_admissions_member(hermes_rel) {
        return None;
    }
    let hermes_resolved = resolve_existing_prefix(hermes_dir)?;
    resolve_confined_target(&hermes_resolved, hermes_rel, is_dir).map(|target| (target, false))
}

fn create_dir_err(err: std::io::Error) -> hermes_core::AgentError {
    hermes_core::AgentError::Io(format!("Create dir error: {err}"))
}

fn archive_io_err(err: std::io::Error) -> hermes_core::AgentError {
    hermes_core::AgentError::Io(format!("Archive entry error: {err}"))
}

fn extract_io_err(err: std::io::Error) -> hermes_core::AgentError {
    hermes_core::AgentError::Io(format!("Extract error: {err}"))
}

#[cfg(unix)]
fn restrict_secret_file_permissions(target: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(mut permissions) = std::fs::metadata(target).map(|m| m.permissions()) {
        permissions.set_mode(0o600);
        let _ = std::fs::set_permissions(target, permissions);
    }
}

fn unpack_regular_entry<R: std::io::Read>(
    entry: &mut tar::Entry<'_, R>,
    target: &Path,
    is_external: bool,
) -> Result<(), hermes_core::AgentError> {
    let parent = target.parent().expect("backup target has parent directory");
    std::fs::create_dir_all(parent).map_err(create_dir_err)?;
    entry.unpack(target).map_err(extract_io_err)?;
    if is_external && backup_secret_like_file(target) {
        #[cfg(unix)]
        restrict_secret_file_permissions(target);
    }
    Ok(())
}

fn is_external_archive_member(path: &Path) -> Option<String> {
    let safe = safe_relative_archive_path(path)?;
    let mut components = safe.components();
    let first = components.next()?.as_os_str();
    let rel = components.as_path();
    (first == CLI_BACKUP_EXTERNAL_PREFIX && !rel.as_os_str().is_empty()).then(|| {
        safe.components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    })
}

pub(super) fn restore_backup_archive_with_roots(
    archive: &mut tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
) -> Result<RestoreReport, hermes_core::AgentError> {
    std::fs::create_dir_all(hermes_dir).map_err(create_dir_err)?;
    let mut report = RestoreReport::default();
    let mut restored_targets = HashSet::new();
    let mut skipped_seen = HashSet::new();

    for entry in archive.entries().map_err(archive_io_err)? {
        let mut entry = entry.map_err(archive_io_err)?;
        let entry_path = entry.path().map_err(archive_io_err)?.into_owned();
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        let is_file = entry_type.is_file();
        if !is_dir && !is_file {
            continue;
        }
        let Some((target, is_external)) =
            restore_archive_entry_target(&entry_path, hermes_dir, external_roots, is_dir)
        else {
            if is_file {
                if let Some(name) = is_external_archive_member(&entry_path) {
                    if skipped_seen.insert(name.clone()) {
                        report.skipped_external.push(name);
                    }
                }
            }
            continue;
        };
        if is_dir {
            std::fs::create_dir_all(&target).map_err(create_dir_err)?;
            continue;
        }
        unpack_regular_entry(&mut entry, &target, is_external)?;
        if restored_targets.insert(target) {
            report.restored += 1;
            if is_external {
                report.restored_external += 1;
            }
        }
    }

    Ok(report)
}

pub(super) fn restore_backup_archive(
    archive: &mut tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Result<RestoreReport, hermes_core::AgentError> {
    let external_roots = ExternalRestoreRoots::from_declared_paths(
        home_dir,
        hermes_dir,
        installed_memory_provider_backup_paths(),
    );
    restore_backup_archive_with_roots(archive, hermes_dir, &external_roots)
}

#[cfg(test)]
#[path = "backup_external_restore_tests.rs"]
mod tests;
