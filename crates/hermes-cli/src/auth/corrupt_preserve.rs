//! Durable preservation of corrupt `auth.json` files before credential-save rebuilds.
//!
//! An unreadable file fails untouched. A valid JSON object with a malformed
//! section is refused because its sibling sections may remain usable. An
//! unparseable or non-object file is copied verbatim into a private bounded
//! slot (`<name>.corrupt`, then `.1`..`.7`) created exclusively and synced
//! before the store is rebuilt; if all 8 slots hold distinct data or the copy
//! fails, nothing is changed.

use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_core::secret_values::{json_error_at, register_credential_json};
use hermes_core::AgentError;
use serde_json::Value;

use super::AuthStore;

const MAX_CORRUPT_COPIES: usize = 8;
const CORRUPT_SUFFIX: &str = ".corrupt";
const CORRUPT_TEMP_MARKER: &str = ".corrupt.tmp-";

pub(super) static PRESERVE_ATTEMPT: AtomicU64 = AtomicU64::new(0);

/// Returns whether `name` is a preserved corrupt auth store or its staging file.
pub fn is_corrupt_auth_store_name(name: &str) -> bool {
    name == "auth.json.corrupt" || name.strip_prefix("auth.json.corrupt.").is_some_and(|tail| {
        tail.starts_with("tmp-")
            || matches!(tail.parse::<usize>(), Ok(slot) if (1..MAX_CORRUPT_COPIES).contains(&slot))
    })
}

fn slot_paths(target: &Path) -> (PathBuf, String, Vec<PathBuf>) {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let base = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("auth.json")
        .to_string();
    let mut slots = Vec::with_capacity(MAX_CORRUPT_COPIES);
    slots.push(parent.join(format!("{base}{CORRUPT_SUFFIX}")));
    for idx in 1..MAX_CORRUPT_COPIES {
        slots.push(parent.join(format!("{base}{CORRUPT_SUFFIX}.{idx}")));
    }
    (parent, base, slots)
}

#[cfg(unix)]
fn is_private_regular_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o7777 == 0o600
}

fn existing_slot_matches(slot: &Path, bytes: &[u8]) -> io::Result<bool> {
    let meta = fs::symlink_metadata(slot)?;
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return Ok(false);
    }
    #[cfg(unix)]
    if !is_private_regular_mode(&meta) {
        return Ok(false);
    }
    let mut file = fs::File::open(slot)?;
    #[cfg(unix)]
    let opened_ok = file
        .metadata()
        .map(|m| m.is_file() && is_private_regular_mode(&m))?;
    #[cfg(not(unix))]
    let opened_ok = file.metadata()?.is_file();
    let mut existing = Vec::with_capacity(bytes.len());
    if opened_ok {
        (&mut file)
            .take((bytes.len() as u64).saturating_add(1))
            .read_to_end(&mut existing)?;
    }
    if opened_ok && existing == bytes {
        #[cfg(unix)]
        file.sync_all()?;
        return Ok(true);
    }
    Ok(false)
}

fn open_private_staging(parent: &Path, base: &str) -> io::Result<(PathBuf, fs::File)> {
    loop {
        let attempt = PRESERVE_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let staged = parent.join(format!(
            "{base}{CORRUPT_TEMP_MARKER}{}-{attempt}",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&staged) {
            Ok(file) => return Ok((staged, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
}

fn write_and_publish_slot(
    parent: &Path,
    base: &str,
    slot: &Path,
    bytes: &[u8],
) -> io::Result<PathBuf> {
    let (staged, mut file) = open_private_staging(parent, base)?;
    let published = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        // Exclusive hard link publishes the complete file without overwriting
        // an existing backup or following a symlink at `slot`.
        fs::hard_link(&staged, slot)
    })();
    drop(file);
    let cleaned = fs::remove_file(&staged);
    published.and(cleaned)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(slot.to_path_buf())
}

pub(super) fn preserve_corrupt_bytes(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let (parent, base, slots) = slot_paths(target);
    let mut vacant = None;
    for slot in &slots {
        match existing_slot_matches(slot, bytes) {
            Ok(true) => {
                #[cfg(unix)]
                fs::File::open(&parent)?.sync_all()?;
                return Ok(slot.clone());
            }
            Ok(false) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                vacant.get_or_insert_with(|| slot.clone());
            }
            Err(err) => return Err(err),
        }
    }
    let slot = vacant.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("all {MAX_CORRUPT_COPIES} corrupt auth backup slots are occupied"),
        )
    })?;
    write_and_publish_slot(&parent, &base, &slot, bytes)
}

fn parse_auth_object(
    path: &Path,
    mut map: serde_json::Map<String, Value>,
) -> Result<AuthStore, AgentError> {
    register_credential_json("auth", &Value::Object(map.clone()));
    if matches!(map.get("providers"), Some(Value::Null)) {
        map.remove("providers");
    }
    serde_json::from_value(Value::Object(map)).map_err(|e| {
        let at = json_error_at(&e);
        AgentError::Config(format!("parse {}: {at}", path.display()))
    })
}

fn io_read_err(path: &Path, err: io::Error) -> AgentError {
    AgentError::Io(format!("read {}: {err}", path.display()))
}

/// Loads `auth.json` before a credential save under the store lock.
///
/// Unparseable or non-object content is preserved to an exclusive private
/// backup copy before returning an empty store for rebuild. Valid JSON objects
/// with malformed fields and unreadable files always fail untouched.
pub(super) fn load_auth_store_for_save(path: &Path) -> Result<AuthStore, AgentError> {
    let target =
        hermes_config::resolve_credential_link_target(path).map_err(|e| io_read_err(path, e))?;
    let bytes = match fs::read(&target) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(AuthStore::default()),
        Err(err) => return Err(io_read_err(path, err)),
    };
    let slice = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    if slice.iter().all(u8::is_ascii_whitespace) {
        return Ok(AuthStore::default());
    }
    match serde_json::from_slice::<Value>(slice) {
        Ok(Value::Object(map)) => parse_auth_object(path, map),
        _ => {
            let preserved = preserve_corrupt_bytes(&target, &bytes).map_err(|err| {
                AgentError::Io(format!("cannot preserve corrupt {}: {err}", path.display()))
            })?;
            tracing::warn!(
                backup = %preserved.display(),
                "auth store is invalid; preserved original bytes before rebuilding"
            );
            Ok(AuthStore::default())
        }
    }
}
