// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Reading the job files for display. The scheduler's own load creates the folder and changes its
//! permissions, and 1 broken file fails it whole. This read writes nothing, takes no lock, names
//! the broken files and has limits.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hermes_core::audit_ledger::open_regular_file_nonblocking;

use super::is_job_file;
use crate::job::CronJob;

/// Largest job file read, in bytes.
const MAX_FILE_BYTES: u64 = 1 << 20;

/// When a read stops before every file is read. Checked between files.
struct Limits {
    files: usize,
    bytes: usize,
    time: Duration,
}

const LIMITS: Limits = Limits {
    files: 1_000,
    bytes: 32 << 20,
    time: Duration::from_secs(5),
};

/// What [`read_jobs`] found, in no set order but for the file names, which are sorted.
#[derive(Debug, Default)]
pub struct JobFiles {
    pub jobs: Vec<CronJob>,
    /// Files that do not open, are not UTF-8 or do not hold a job. Any of them stops the
    /// scheduler's own load.
    pub unreadable: Vec<String>,
    /// Files over 1 MiB, which are not read. The scheduler has no such limit.
    pub too_large: Vec<String>,
    /// Whether a limit ended the read, so some files were not looked at.
    pub stopped_early: bool,
}

/// Reads the job files in `dir`, a [`FileJobPersistence`](super::FileJobPersistence) folder. A
/// folder that does not exist has no jobs.
pub fn read_jobs(dir: &Path) -> io::Result<JobFiles> {
    match std::fs::read_dir(dir) {
        Ok(entries) => read_files(entries.map(|entry| Ok(entry?.path())), &LIMITS),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(JobFiles::default()),
        Err(e) => Err(e),
    }
}

fn read_files(
    paths: impl Iterator<Item = io::Result<PathBuf>>,
    limits: &Limits,
) -> io::Result<JobFiles> {
    let started = Instant::now();
    let mut found = JobFiles::default();
    let (mut files, mut bytes) = (0, 0);
    for path in paths {
        let path = path?;
        if !is_job_file(&path) {
            continue;
        }
        if files >= limits.files || bytes >= limits.bytes || started.elapsed() >= limits.time {
            found.stopped_early = true;
            break;
        }
        files += 1;
        let name = || {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        let mut contents = Vec::new();
        let opened = read_up_to(&path, MAX_FILE_BYTES + 1, &mut contents);
        bytes += contents.len();
        if contents.len() as u64 > MAX_FILE_BYTES {
            found.too_large.push(name());
        } else if let Some(job) = opened.and_then(|()| parse(&contents)) {
            found.jobs.push(job);
        } else if !removed(&path) {
            found.unreadable.push(name());
        }
    }
    found.unreadable.sort();
    found.too_large.sort();
    Ok(found)
}

fn read_up_to(path: &Path, limit: u64, contents: &mut Vec<u8>) -> Option<()> {
    let file = open_regular_file_nonblocking(path).ok()?;
    file.take(limit).read_to_end(contents).ok().map(drop)
}

fn parse(contents: &[u8]) -> Option<CronJob> {
    serde_json::from_str(std::str::from_utf8(contents).ok()?).ok()
}

/// Whether a listed file is gone since: a job removed during the read is not a fault. A link to
/// nothing is one, as the scheduler cannot load it.
fn removed(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests;
