// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[derive(Debug, Clone, Copy)]
pub(super) struct RestoreLimits {
    pub(super) max_entries: usize,
    pub(super) max_entry_bytes: u64,
    pub(super) max_total_bytes: u64,
}

const MAX_RESTORE_BYTES: u64 = 512 * 1024 * 1024;

/// 1 file can use the whole total, as all the chats of a home are in 1 database.
const DEFAULT_RESTORE_LIMITS: RestoreLimits = RestoreLimits {
    max_entries: 10_000,
    max_entry_bytes: MAX_RESTORE_BYTES,
    max_total_bytes: MAX_RESTORE_BYTES,
};

type BackupReader = flate2::read::GzDecoder<std::fs::File>;

fn visit_backup_entries<R: std::io::Read>(
    archive: &mut tar::Archive<R>,
    limits: RestoreLimits,
    mut visit: impl FnMut(tar::Entry<'_, R>) -> Result<(), hermes_core::AgentError>,
) -> Result<(), hermes_core::AgentError> {
    let mut remaining = limits.max_total_bytes;
    for (index, entry) in archive.entries().map_err(archive_io_err)?.enumerate() {
        if index >= limits.max_entries {
            return Err(hermes_core::AgentError::Io(
                "Archive entry error: backup archive exceeds maximum entry count".into(),
            ));
        }
        let entry = entry.map_err(archive_io_err)?;
        // Use the effective size, including PAX metadata, even for skipped files.
        if entry.size() > limits.max_entry_bytes {
            return Err(hermes_core::AgentError::Io(
                "backup archive entry exceeds uncompressed size limit".into(),
            ));
        }
        remaining = remaining.checked_sub(entry.size()).ok_or_else(|| {
            hermes_core::AgentError::Io(
                "backup archive exceeds cumulative uncompressed size limit".into(),
            )
        })?;
        visit(entry)?;
    }
    Ok(())
}

struct BackupFile {
    name: PathBuf,
    is_database: bool,
}

/// Copy only the compressed bytes read during preflight. A concurrent edit
/// to the input cannot change the second pass or invalidate its budget.
fn checked_backup(
    archive: tar::Archive<BackupReader>,
    limits: RestoreLimits,
) -> Result<(tar::Archive<BackupReader>, Vec<BackupFile>), hermes_core::AgentError> {
    use std::io::{Read, Seek, Write};

    fn with_context<T>(step: &str, result: std::io::Result<T>) -> std::io::Result<T> {
        result.map_err(|e| std::io::Error::new(e.kind(), format!("{step}: {e}")))
    }

    struct Snapshot<'a> {
        source: std::fs::File,
        copy: &'a mut std::fs::File,
    }

    impl Read for Snapshot<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.source.read(buf)?;
            with_context("Write backup snapshot", self.copy.write_all(&buf[..n]))?;
            Ok(n)
        }
    }

    let mut source = archive.into_inner().into_inner();
    with_context("Rewind backup", source.rewind())?;
    let mut copy = with_context("Create backup snapshot", tempfile::tempfile())?;
    let reader = Snapshot {
        source,
        copy: &mut copy,
    };
    let mut check = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let mut members = Vec::new();
    // Decode every name before the first write, including names Windows cannot represent.
    visit_backup_entries(&mut check, limits, |mut entry| {
        let name = entry.path().map_err(archive_io_err)?.into_owned();
        if entry.header().entry_type().is_file() {
            members.push(BackupFile {
                name,
                is_database: is_database(&mut entry).map_err(archive_io_err)?,
            });
        }
        Ok(())
    })?;
    drop(check);
    with_context("Rewind backup snapshot", copy.rewind())?;
    Ok((tar::Archive::new(BackupReader::new(copy)), members))
}

/// Readies the database each of `members` replaces, before anything is written. Returns the files
/// that `members` replace, each once, with the name of a member that replaces it.
fn settle_replaced_databases(
    members: &[BackupFile],
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
) -> Result<Vec<(PathBuf, PathBuf)>, hermes_core::AgentError> {
    let Some(hermes_resolved) = resolve_existing_prefix_io(hermes_dir).map_err(create_dir_err)?
    else {
        return Ok(Vec::new());
    };
    let mut targets = std::collections::HashMap::new();
    let (mut replaced, mut seen) = (Vec::new(), HashSet::new());
    for member in members {
        let Some(parsed) = parse_archive_member(&member.name) else {
            continue;
        };
        if let Some(plan) =
            resolve_parsed_member_plan(&parsed, &hermes_resolved, external_roots, false)
                .map_err(create_dir_err)?
        {
            // A partial restore must never pair an incoming log with the old database.
            if let Some((db, _)) = live_files::side_file_owner(&plan.target)? {
                if targets.get(db) != Some(&true) && live_files::is_database_file(db)? {
                    return Err(hermes_core::AgentError::Config(format!(
                        "Cannot restore a log for {} without its database first. Nothing was restored.",
                        db.display()
                    )));
                }
            }
            if seen.insert(plan.target.clone()) {
                replaced.push((member.name.clone(), plan.target.clone()));
            }
            // Even a plain archive file can replace a database with a live log.
            if member.is_database || live_files::is_database_file(&plan.target)? {
                targets.insert(plan.target, member.is_database);
            }
        }
    }
    if let Some((_, folder)) = replaced.iter().find(|(_, target)| target.is_dir()) {
        return Err(hermes_core::AgentError::Config(format!(
            "{} is a folder, but this archive holds a file of that name. Move the folder and \
             import again. Nothing was restored.",
            folder.display()
        )));
    }
    for target in targets.into_keys() {
        settle_database(&target)?;
    }
    replaced.retain(|(_, target)| target.is_file());
    Ok(replaced)
}

struct LimitedRestoreReader<'a, R> {
    inner: &'a mut R,
    entry_bytes: u64,
    total_bytes: &'a mut u64,
    limits: RestoreLimits,
}

impl<R: std::io::Read> std::io::Read for LimitedRestoreReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.entry_bytes = self.entry_bytes.saturating_add(n as u64);
        *self.total_bytes = self.total_bytes.saturating_add(n as u64);
        if self.entry_bytes > self.limits.max_entry_bytes {
            return Err(std::io::Error::other(
                "backup archive entry exceeds uncompressed size limit",
            ));
        }
        if *self.total_bytes > self.limits.max_total_bytes {
            return Err(std::io::Error::other(
                "backup archive exceeds cumulative uncompressed size limit",
            ));
        }
        Ok(n)
    }
}

#[cfg(test)]
pub(super) fn restore_backup_archive_with_roots(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
) -> Result<RestoreReport, hermes_core::AgentError> {
    restore_backup_archive_with_limits(archive, hermes_dir, external_roots, DEFAULT_RESTORE_LIMITS)
}

#[cfg(test)]
pub(super) fn restore_backup_archive_with_limits(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
) -> Result<RestoreReport, hermes_core::AgentError> {
    check_and_restore(archive, hermes_dir, external_roots, limits, |_| Ok(()))
}

fn check_and_restore(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
    keep: impl FnOnce(&[(PathBuf, PathBuf)]) -> Result<(), hermes_core::AgentError>,
) -> Result<RestoreReport, hermes_core::AgentError> {
    let (archive, files) = checked_backup(archive, limits)?;
    // A gateway can start whilst a large archive is being checked.
    refuse_running_gateway(hermes_dir)?;
    let stamp = |files: &[(PathBuf, PathBuf)]| -> std::io::Result<Vec<_>> {
        files
            .iter()
            .map(|(_, path)| crate::commands::backup_command::import_file_stamp(path))
            .collect()
    };
    let replaced = settle_replaced_databases(&files, hermes_dir, external_roots)?;
    let before = stamp(&replaced)?;
    keep(&replaced)?;
    // Even an empty home can acquire a gateway or a new chat after the first scan.
    refuse_running_gateway(hermes_dir)?;
    let now = settle_replaced_databases(&files, hermes_dir, external_roots)?;
    if now != replaced || stamp(&now).ok() != Some(before) {
        return Err(hermes_core::AgentError::Config(
            "The files this import replaces changed whilst it was getting ready. Nothing was \
             replaced, so you can delete any copy it just made. Close every session using \
             this home and import again."
                .into(),
        ));
    }
    restore_checked_backup(archive, hermes_dir, external_roots, limits)
}

/// Whether an import would accept the size of `archive`. One that cannot be read is an error.
pub(super) fn within_restore_limits(
    archive: &std::fs::File,
) -> Result<bool, hermes_core::AgentError> {
    let check = |limits: RestoreLimits| -> Result<(), hermes_core::AgentError> {
        let mut file = archive;
        std::io::Seek::rewind(&mut file)?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        visit_backup_entries(&mut archive, limits, |_| Ok(()))
    };
    if check(DEFAULT_RESTORE_LIMITS).is_ok() {
        return Ok(true);
    }
    check(RestoreLimits {
        max_entries: usize::MAX,
        max_entry_bytes: u64::MAX,
        max_total_bytes: u64::MAX,
    })?;
    Ok(false)
}

/// What to tell the user about a finished backup that an import would refuse for its size, else
/// nothing. A backup that cannot be read back is an error.
pub(super) fn size_note(backup: &std::fs::File) -> Result<&'static str, hermes_core::AgentError> {
    Ok(if within_restore_limits(backup)? {
        ""
    } else {
        "\nThis backup is too large for `reformed import`, which takes 10,000 entries and 512 MiB \
         unpacked. To restore it, unpack it by hand."
    })
}

fn restore_checked_backup(
    mut archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
) -> Result<RestoreReport, hermes_core::AgentError> {
    std::fs::create_dir_all(hermes_dir).map_err(create_dir_err)?;
    let hermes_resolved = hermes_dir.canonicalize().map_err(create_dir_err)?;
    let mut report = RestoreReport::default();
    let mut restored_targets: HashSet<RestoredFileId> = HashSet::new();
    let mut skipped_seen: HashSet<PathBuf> = HashSet::new();
    let mut total_bytes: u64 = 0;

    let written = visit_backup_entries(&mut archive, limits, |mut entry| {
        let entry_path = entry.path().map_err(archive_io_err)?.into_owned();
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        if !is_dir && !entry_type.is_file() {
            return Ok(());
        }
        let Some(parsed) = parse_archive_member(&entry_path) else {
            return Ok(());
        };
        let Some(plan) =
            resolve_parsed_member_plan(&parsed, &hermes_resolved, external_roots, is_dir)
                .map_err(create_dir_err)?
        else {
            record_skipped(&parsed, is_dir, &mut skipped_seen, &mut report);
            return Ok(());
        };
        if is_dir {
            ensure_confined_dir(&plan.root, &plan.confined_rel)
                .map_err(confined_fs_error_to_agent)?;
            return Ok(());
        }
        let meta = RestoredFileMeta {
            restrict_secret: backup_secret_like_file(&plan.target),
            mode: entry.header().mode().ok(),
            mtime: entry.header().mtime().ok().filter(|secs| *secs > 0),
        };
        let mut bounded = LimitedRestoreReader {
            inner: &mut entry,
            entry_bytes: 0,
            total_bytes: &mut total_bytes,
            limits,
        };
        let outcome = write_confined_file(&plan.root, &plan.confined_rel, &mut bounded, meta)
            .map_err(confined_fs_error_to_agent)?;
        record_restored_file(
            outcome,
            plan.is_external,
            &mut restored_targets,
            &mut report,
        );
        Ok(())
    });

    match written {
        Ok(()) => Ok(report),
        Err(hermes_core::AgentError::Io(why)) if report.restored > 0 => {
            Err(hermes_core::AgentError::Io(format!(
                "{why}. {} file(s) were already restored. Fix the cause, run the command printed \
                 above if it says how to put your files back, then import again",
                report.restored
            )))
        }
        Err(err) => Err(err),
    }
}

/// Restores `archive` into `hermes_dir`. When it would replace files, first gives `keep` each of
/// them with its member name, and writes nothing if that fails or the files change meanwhile.
pub(super) fn restore_backup_archive(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    homes: &[PathBuf],
    keep: impl FnOnce(&[(PathBuf, PathBuf)]) -> Result<(), hermes_core::AgentError>,
) -> Result<RestoreReport, hermes_core::AgentError> {
    let declared_paths = installed_memory_provider_backup_paths();
    let external_roots = ExternalRestoreRoots::from_homes(homes, hermes_dir, &declared_paths);
    check_and_restore(
        archive,
        hermes_dir,
        &external_roots,
        DEFAULT_RESTORE_LIMITS,
        |files| {
            if files.is_empty() {
                Ok(())
            } else {
                keep(files)
            }
        },
    )
}
