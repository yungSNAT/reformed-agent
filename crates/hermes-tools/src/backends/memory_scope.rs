//! Trusted workspace binding, strict project-memory path containment and profile-local
//! keyed HMAC-SHA-256 provenance hashing (zero extra dependencies, MIT-licensed).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use hermes_core::ToolError;
use sha2::{Digest, Sha256};

/// Version tag for keyed HMAC-SHA-256 excerpt digests in [`super::memory_store::MemoryProvenance`].
pub const PROVENANCE_HMAC_VERSION: u8 = 1;

const PROJECT_HERMES_DIR: &str = ".hermes";
const PROJECT_MEMORY_SUBDIR: &str = "project-memory";
const PROVENANCE_KEY_FILE: &str = ".provenance.key";

/// Immutable trusted workspace authority established once for a session.
///
/// Project-scoped memory must never fall back to `std::env::current_dir()` or accept an
/// arbitrary root path supplied by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBinding {
    workspace_id: String,
    canonical_root: PathBuf,
}

impl WorkspaceBinding {
    /// Validates `root` as an existing, non-symlink directory and binds its canonical path.
    pub fn bind(root: &Path) -> Result<Self, ToolError> {
        let meta = std::fs::symlink_metadata(root).map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Workspace root '{}' is not accessible: {e}",
                root.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ToolError::ExecutionFailed(format!(
                "Workspace root '{}' must be a real directory (symlinks are refused)",
                root.display()
            )));
        }
        let canonical_root = std::fs::canonicalize(root).map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Failed to canonicalize workspace root '{}': {e}",
                root.display()
            ))
        })?;
        let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
        let workspace_id = hex_encode(&digest[..8]);
        Ok(Self {
            workspace_id,
            canonical_root,
        })
    }

    #[must_use]
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Verifies that every existing component from `canonical_root` down to `rel` is free of
    /// traversal (`..`), absolute prefixes and symbolic links.
    pub fn resolve_strict_relative(&self, rel: &Path) -> Result<PathBuf, ToolError> {
        let mut cur = self.canonical_root.clone();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => {
                    cur.push(seg);
                    if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                        if meta.file_type().is_symlink() {
                            return Err(ToolError::ExecutionFailed(format!(
                                "Refusing symlink inside project memory path: {}",
                                cur.display()
                            )));
                        }
                    }
                }
                _ => {
                    return Err(ToolError::InvalidParams(format!(
                        "Path '{}' escapes workspace containment",
                        rel.display()
                    )));
                }
            }
        }
        Ok(cur)
    }
}

/// Ensures `<workspace>/.hermes/project-memory` exists with restrictive permissions and a
/// `.gitignore` (`*`) so project memory stays private/untracked by default.
pub fn ensure_private_project_memory_dir(binding: &WorkspaceBinding) -> Result<PathBuf, ToolError> {
    let hermes_dir = binding.resolve_strict_relative(Path::new(PROJECT_HERMES_DIR))?;
    create_private_dir_checked(&hermes_dir)?;
    let mem_dir = binding
        .resolve_strict_relative(&Path::new(PROJECT_HERMES_DIR).join(PROJECT_MEMORY_SUBDIR))?;
    create_private_dir_checked(&mem_dir)?;
    let gitignore = binding.resolve_strict_relative(
        &Path::new(PROJECT_HERMES_DIR)
            .join(PROJECT_MEMORY_SUBDIR)
            .join(".gitignore"),
    )?;
    if !gitignore.exists() {
        write_private_atomic(&gitignore, b"*\n")?;
    }
    Ok(mem_dir)
}

/// Returns the strict project memory file path `<workspace>/.hermes/project-memory/MEMORY.md`
/// without creating directories, rejecting any symlink along the path.
pub fn existing_project_memory_file(
    binding: &WorkspaceBinding,
) -> Result<Option<PathBuf>, ToolError> {
    let rel = Path::new(PROJECT_HERMES_DIR)
        .join(PROJECT_MEMORY_SUBDIR)
        .join("MEMORY.md");
    let path = binding.resolve_strict_relative(&rel)?;
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ToolError::ExecutionFailed(format!(
            "Refusing symlinked project memory file: {}",
            path.display()
        ))),
        Ok(meta) if meta.is_file() => Ok(Some(path)),
        Ok(_) => Err(ToolError::ExecutionFailed(format!(
            "Project memory path is not a regular file: {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ToolError::ExecutionFailed(format!(
            "Failed to inspect project memory file: {e}"
        ))),
    }
}

fn create_private_dir_checked(dir: &Path) -> Result<(), ToolError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ToolError::ExecutionFailed(format!(
                "Refusing symlink in project memory directory: {}",
                dir.display()
            )));
        }
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(ToolError::ExecutionFailed(format!(
                "Non-directory obstruction at {}",
                dir.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(ToolError::ExecutionFailed(format!(
                "Failed to inspect directory '{}': {e}",
                dir.display()
            )));
        }
    }
    std::fs::create_dir(dir).map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to create '{}': {e}", dir.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Atomically writes `bytes` to `target` with owner-only permissions on Unix, refusing any
/// existing symlink at `target`.
pub fn write_private_atomic(target: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    if let Ok(meta) = std::fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(ToolError::ExecutionFailed(format!(
                "Refusing to overwrite symlink '{}'",
                target.display()
            )));
        }
    }
    let parent = target.parent().ok_or_else(|| {
        ToolError::ExecutionFailed(format!(
            "Path '{}' has no parent directory",
            target.display()
        ))
    })?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("memory"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp_path).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "Failed to create temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ToolError::ExecutionFailed(format!(
            "Failed to write temp file '{}': {e}",
            tmp_path.display()
        )));
    }
    drop(file);
    std::fs::rename(&tmp_path, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        ToolError::ExecutionFailed(format!("Failed to publish '{}': {e}", target.display()))
    })
}

/// Acquires an exclusive cross-process OS lock file inside `dir`.
pub fn acquire_store_lock(dir: &Path) -> Result<File, ToolError> {
    std::fs::create_dir_all(dir).map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to create '{}': {e}", dir.display()))
    })?;
    let lock_path = dir.join("memory.lock");
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path) {
        if meta.file_type().is_symlink() {
            return Err(ToolError::ExecutionFailed(format!(
                "Refusing symlinked lock file '{}'",
                lock_path.display()
            )));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&lock_path).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "Failed to open lock '{}': {e}",
            lock_path.display()
        ))
    })?;
    file.lock().map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to lock '{}': {e}", lock_path.display()))
    })?;
    Ok(file)
}

/// Profile-local 32-byte secret used to compute dictionary-resistant keyed HMAC-SHA-256
/// excerpt digests for memory provenance traces.
#[derive(Clone)]
pub struct ProvenanceKey {
    bytes: [u8; 32],
    key_id: String,
}

impl ProvenanceKey {
    /// Loads or creates the owner-only provenance key inside `dir`.
    pub fn load_or_create(dir: &Path) -> Result<Self, ToolError> {
        std::fs::create_dir_all(dir).map_err(|e| {
            ToolError::ExecutionFailed(format!("Failed to create '{}': {e}", dir.display()))
        })?;
        let key_path = dir.join(PROVENANCE_KEY_FILE);
        let bytes = match std::fs::read(&key_path) {
            Ok(raw) if raw.len() == 32 => {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&raw);
                arr
            }
            _ => {
                let mut arr = [0u8; 32];
                arr[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                arr[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                write_private_atomic(&key_path, &arr)?;
                arr
            }
        };
        let key_id = hex_encode(&Sha256::digest(bytes)[..4]);
        Ok(Self { bytes, key_id })
    }

    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Computes RFC 2104 HMAC-SHA-256 hex digest over `data` using this profile's secret key.
    #[must_use]
    pub fn hmac_sha256_hex(&self, data: &[u8]) -> String {
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for (i, &b) in self.bytes.iter().enumerate() {
            ipad[i] ^= b;
            opad[i] ^= b;
        }
        let mut inner = Sha256::new();
        inner.update(ipad);
        inner.update(data);
        let inner_hash = inner.finalize();

        let mut outer = Sha256::new();
        outer.update(opad);
        outer.update(inner_hash);
        hex_encode(&outer.finalize())
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
