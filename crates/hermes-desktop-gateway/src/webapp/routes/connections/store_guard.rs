// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! FD-pinned, bounded, owner-checked I/O for `gateway-connections.json`.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use super::{refused, StoreError};

/// Maximum size accepted for `gateway-connections.json` (4 MiB).
pub(super) const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn unreadable(_: io::Error) -> StoreError {
    StoreError::Busy("gateway connections store is unreadable".into())
}

fn write_busy() -> StoreError {
    StoreError::Busy("gateway connections store could not be written".into())
}

pub(super) fn check_store_owner(file_uid: u32, expected_uid: u32) -> Result<(), StoreError> {
    if file_uid != expected_uid {
        return Err(StoreError::Busy(
            "gateway connections store is not a file this user owns".into(),
        ));
    }
    Ok(())
}

fn tighten_store_permissions(file: &File, meta: &std::fs::Metadata) -> Result<(), StoreError> {
    if meta.mode() & 0o077 != 0 {
        let owner_only = Permissions::from_mode(0o600);
        file.set_permissions(owner_only).map_err(unreadable)?;
    }
    Ok(())
}

fn open_store_file(path: &Path) -> Result<Option<File>, StoreError> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(crate::bounded_read::PRIVATE_OPEN_FLAGS)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(unreadable(err)),
    }
}

/// Opens `path` without following symlinks or blocking on special files, checks that it is a
/// regular file owned by this user, and tightens loose permissions on the open descriptor.
pub(super) fn open_guarded_store(path: &Path) -> Result<Option<File>, StoreError> {
    let Some(file) = open_store_file(path)? else {
        return Ok(None);
    };
    let meta = file.metadata().map_err(unreadable)?;
    if !meta.file_type().is_file() {
        return Err(StoreError::Busy(
            "gateway connections store is unreadable".into(),
        ));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    check_store_owner(meta.uid(), unsafe { libc::geteuid() })?;
    tighten_store_permissions(&file, &meta)?;
    Ok(Some(file))
}

fn read_store_bytes(file: File) -> Result<Vec<u8>, StoreError> {
    crate::bounded_read::read_bounded(file, MAX_STORE_BYTES).map_err(|_| {
        StoreError::Busy("gateway connections store is too large or unreadable".into())
    })
}

/// The document as stored (`None` for no file) and whether an existing file failed to parse.
/// Any read failure other than a missing file refuses, as upstream: it says nothing about the
/// content. A file owned by another user is refused; one others may read is closed to 0600
/// on the open descriptor before its secrets are read.
pub(crate) fn read_doc(path: &Path) -> Result<(Option<Map<String, Value>>, bool), StoreError> {
    let Some(file) = open_guarded_store(path)? else {
        return Ok((None, false));
    };
    let raw = read_store_bytes(file)?;
    let text = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    match serde_json::from_slice::<Value>(text) {
        Ok(Value::Object(doc)) => Ok((Some(doc), false)),
        _ => Ok((None, true)),
    }
}

pub(super) fn write_new_owner_only(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dest)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn backup_corrupt_store(path: &Path) -> Result<(), StoreError> {
    let Some(file) = open_guarded_store(path).map_err(|_| write_busy())? else {
        return Err(write_busy());
    };
    let raw = read_store_bytes(file).map_err(|_| write_busy())?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".corrupt-{millis}"));
    write_new_owner_only(&PathBuf::from(aside), &raw).map_err(|_| write_busy())
}

/// Replaces the store whole: a temporary file of mode 0600 in the same folder, then a rename.
pub(super) fn write_doc(
    path: &Path,
    doc: &Map<String, Value>,
    corrupt: bool,
) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec_pretty(doc).map_err(|_| refused("unserialisable store"))?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(refused("Gateway connections store exceeds 4 MiB."));
    }
    if corrupt {
        backup_corrupt_store(path)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    let temp = PathBuf::from(temp);
    let renamed = write_new_owner_only(&temp, &bytes).and_then(|()| std::fs::rename(&temp, path));
    if renamed.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    renamed.map_err(|_| write_busy())
}
