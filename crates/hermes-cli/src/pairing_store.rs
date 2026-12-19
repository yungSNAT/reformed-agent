//! Pairing store — manages `~/.hermes/pairing.json`.
//!
//! Tracks paired devices with pending/approved/revoked status and
//! generates shared secrets on approval.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Maximum pairing store size accepted when reading from disk (1 MiB).
const MAX_PAIRING_STORE_BYTES: usize = 1024 * 1024;

/// Return `true` when `path` is a symlink or junction (including dangling links).
pub fn is_leaf_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn open_regular_file_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    let rejected = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_file()
    };
    #[cfg(not(windows))]
    let rejected = !meta.file_type().is_file();
    if rejected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing non-regular file or symlink: {}", path.display()),
        ));
    }
    Ok(file)
}

/// Read a regular file without following symlinks, failing if its size exceeds `max_bytes`.
pub fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = open_regular_file_no_follow(path)?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum size of {} bytes",
                path.display(),
                max_bytes
            ),
        ));
    }
    Ok(buf)
}

/// Read a UTF-8 regular file without following symlinks, failing if its size exceeds `max_bytes`.
pub fn read_regular_file_bounded_utf8(path: &Path, max_bytes: usize) -> std::io::Result<String> {
    let bytes = read_regular_file_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not valid UTF-8: {err}", path.display()),
        )
    })
}

/// Persistent store backed by `pairing.json`.
pub struct PairingStore {
    path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: String,
    pub name: Option<String>,
    pub status: PairingStatus,
    pub created_at: String,
    pub last_seen: Option<String>,
    pub shared_secret: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingStatus {
    Pending,
    Approved,
    Revoked,
}

impl std::fmt::Display for PairingStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingStatus::Pending => write!(f, "pending"),
            PairingStatus::Approved => write!(f, "approved"),
            PairingStatus::Revoked => write!(f, "revoked"),
        }
    }
}

impl PairingStore {
    /// Open (or create) the store at the given path.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Default location: `~/.hermes/pairing.json`.
    pub fn default_path() -> PathBuf {
        hermes_config::hermes_home().join("pairing.json")
    }

    /// Open the store at the default location.
    pub fn open_default() -> Self {
        Self::new(Self::default_path())
    }

    /// Load all devices from disk. Returns an empty vec if the file is missing.
    pub fn load(&self) -> Result<Vec<PairedDevice>, String> {
        let data = match read_regular_file_bounded_utf8(&self.path, MAX_PAIRING_STORE_BYTES) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(format!("Failed to read {}: {}", self.path.display(), err));
            }
        };
        serde_json::from_str(&data)
            .map_err(|e| format!("Failed to parse {}: {}", self.path.display(), e))
    }

    /// Persist the full device list to disk with owner-only permissions.
    pub fn save(&self, devices: &[PairedDevice]) -> Result<(), String> {
        if is_leaf_symlink(&self.path) {
            return Err(format!(
                "Refusing to write through symlink {}",
                self.path.display()
            ));
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create dir: {}", e))?;
        }
        let json = serde_json::to_string_pretty(devices)
            .map_err(|e| format!("Serialization error: {}", e))?;
        hermes_config::atomic_write_owner_only(&self.path, json.as_bytes())
            .map_err(|e| format!("Failed to write {}: {}", self.path.display(), e))
    }

    /// List all devices.
    pub fn list(&self) -> Result<Vec<PairedDevice>, String> {
        self.load()
    }

    /// Approve a pending device: set status to `Approved` and generate a shared secret.
    pub fn approve(&self, device_id: &str) -> Result<PairedDevice, String> {
        let mut devices = self.load()?;
        let dev = devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or_else(|| format!("Device '{}' not found", device_id))?;

        if dev.status != PairingStatus::Pending {
            return Err(format!(
                "Device '{}' is not pending (current status: {})",
                device_id, dev.status
            ));
        }

        dev.status = PairingStatus::Approved;
        dev.shared_secret = Some(generate_shared_secret());
        dev.last_seen = Some(hermes_core::time::now_rfc3339());

        let result = dev.clone();
        self.save(&devices)?;
        Ok(result)
    }

    /// Revoke an approved device.
    pub fn revoke(&self, device_id: &str) -> Result<PairedDevice, String> {
        let mut devices = self.load()?;
        let dev = devices
            .iter_mut()
            .find(|d| d.device_id == device_id)
            .ok_or_else(|| format!("Device '{}' not found", device_id))?;

        dev.status = PairingStatus::Revoked;
        dev.shared_secret = None;
        dev.last_seen = Some(hermes_core::time::now_rfc3339());

        let result = dev.clone();
        self.save(&devices)?;
        Ok(result)
    }

    /// Remove all pending pairing requests. Returns the count removed.
    pub fn clear_pending(&self) -> Result<usize, String> {
        let mut devices = self.load()?;
        let before = devices.len();
        devices.retain(|d| d.status != PairingStatus::Pending);
        let removed = before - devices.len();
        self.save(&devices)?;
        Ok(removed)
    }
}

/// Generate a 32-byte lowercase hex shared secret using the OS CSPRNG.
fn generate_shared_secret() -> String {
    let mut buf = [0u8; 32];
    rand::fill(&mut buf[..]);
    hex::encode(buf)
}

#[cfg(test)]
#[path = "pairing_store_sec_tests.rs"]
pub(crate) mod sec_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, PairingStore) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let store = PairingStore::new(dir.path().join("pairing.json"));
        (dir, store)
    }

    fn sample_device(
        device_id: &str,
        name: Option<&str>,
        status: PairingStatus,
        shared_secret: Option<&str>,
    ) -> PairedDevice {
        PairedDevice {
            device_id: device_id.into(),
            name: name.map(Into::into),
            status,
            created_at: "2025-01-01T00:00:00Z".into(),
            last_seen: None,
            shared_secret: shared_secret.map(Into::into),
        }
    }

    #[test]
    fn test_roundtrip_empty() {
        let (_dir, store) = temp_store();
        store.save(&[]).expect("save empty store");
        let loaded = store.load().expect("load empty store");
        assert!(loaded.is_empty());
    }

    #[test]
    fn test_approve_pending_device() {
        let (_dir, store) = temp_store();
        let devices = vec![sample_device(
            "dev-1",
            Some("Test Phone"),
            PairingStatus::Pending,
            None,
        )];
        store.save(&devices).expect("save pending device");

        let approved = store.approve("dev-1").expect("approve device");
        assert_eq!(approved.status, PairingStatus::Approved);
        let secret = approved
            .shared_secret
            .expect("approved device has shared secret");
        assert_eq!(secret.len(), 64);
    }

    #[test]
    fn test_approve_nonexistent_fails() {
        let (_dir, store) = temp_store();
        store.save(&[]).expect("save empty store");
        assert!(store.approve("no-such-device").is_err());
    }

    #[test]
    fn test_revoke_device() {
        let (_dir, store) = temp_store();
        let devices = vec![sample_device(
            "dev-2",
            None,
            PairingStatus::Approved,
            Some("abc123"),
        )];
        store.save(&devices).expect("save approved device");

        let revoked = store.revoke("dev-2").expect("revoke device");
        assert_eq!(revoked.status, PairingStatus::Revoked);
        assert!(revoked.shared_secret.is_none());
    }

    #[test]
    fn test_clear_pending() {
        let (_dir, store) = temp_store();
        let devices = vec![
            sample_device("pending-1", None, PairingStatus::Pending, None),
            sample_device("approved-1", None, PairingStatus::Approved, Some("secret")),
        ];
        store.save(&devices).expect("save mixed devices");

        let removed = store.clear_pending().expect("clear pending devices");
        assert_eq!(removed, 1);

        let remaining = store.load().expect("reload remaining devices");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].device_id, "approved-1");
    }

    #[test]
    fn test_generate_shared_secret_length() {
        let s = generate_shared_secret();
        assert_eq!(s.len(), 64);
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_save_rejects_uncreatable_parent_and_parentless_root() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").expect("write blocker file");
        let err = PairingStore::new(blocker.join("devices.json"))
            .save(&[])
            .expect_err("parent file should block dir creation");
        assert!(err.contains("Failed to create dir"), "{err}");

        assert!(PairingStore::new(PathBuf::from("/")).save(&[]).is_err());
    }
}
