//! One-shot Git hook discovery, SHA-256 content pinning and approval binding (`T3C-4`).
//!
//! Operator-requested Git operations may execute local repository hooks with
//! the privileges of the Git process. Below [`hermes_core::authority::PermissionMode::FullAccess`],
//! applicable hooks require a one-shot approval bound to the session generation,
//! repository identity, operation, refs, arguments, effective `core.hooksPath`
//! and SHA-256 digest of every active hook file. Any change before execution
//! invalidates the approval.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use hermes_core::authority::PermissionEnvelope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

/// Maximum hook file size hashed for content pinning (2 MiB).
pub const MAX_HOOK_BYTES: u64 = 2 * 1024 * 1024;

const SANITIZED_GIT_ENV_KEYS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
];

/// Git operation category determining which repository hooks may fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitHookOperation {
    Commit,
    Push,
    Merge,
    Rebase,
    Checkout,
    OtherRefUpdate,
    /// HTTP/API-only operation (e.g. pull request API) that does not invoke Git.
    ApiOnly,
}

impl GitHookOperation {
    /// Returns the ordered list of hook filenames that Git may invoke for this operation.
    #[must_use]
    pub const fn candidate_hooks(self) -> &'static [&'static str] {
        match self {
            Self::Commit => &[
                "pre-commit",
                "prepare-commit-msg",
                "commit-msg",
                "post-commit",
                "reference-transaction",
            ],
            Self::Push => &["pre-push", "reference-transaction"],
            Self::Merge => &[
                "pre-merge-commit",
                "prepare-commit-msg",
                "commit-msg",
                "post-merge",
                "reference-transaction",
            ],
            Self::Rebase => &["pre-rebase", "post-rewrite", "reference-transaction"],
            Self::Checkout => &["post-checkout", "reference-transaction"],
            Self::OtherRefUpdate => &["reference-transaction"],
            Self::ApiOnly => &[],
        }
    }

    #[must_use]
    const fn tag(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::Checkout => "checkout",
            Self::OtherRefUpdate => "other_ref_update",
            Self::ApiOnly => "api_only",
        }
    }
}

/// Content-pinned identity of one executable hook discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedHook {
    pub name: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Resolved repository identity and hook discovery outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDiscovery {
    pub repo_common_dir: PathBuf,
    pub hooks_dir: PathBuf,
    pub hooks: Vec<DetectedHook>,
}

/// Discovery outcome distinguishing verified hooks from ambiguous/unverifiable state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDiscoveryOutcome {
    Verified(HookDiscovery),
    Ambiguous(String),
}

/// Operation-specific approval request bound to exact discovered hooks and arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookApprovalRequest {
    pub session_generation: u64,
    pub repo_common_dir: PathBuf,
    pub operation: GitHookOperation,
    pub refs: Vec<String>,
    pub args: Vec<String>,
    pub hooks_dir: PathBuf,
    pub hooks: Vec<DetectedHook>,
}

impl HookApprovalRequest {
    /// Computes a deterministic SHA-256 digest binding every field of this request.
    #[must_use]
    pub fn binding_sha256(&self) -> String {
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, b"v1");
        hash_field(&mut hasher, &self.session_generation.to_le_bytes());
        hash_field(
            &mut hasher,
            self.repo_common_dir.to_string_lossy().as_bytes(),
        );
        hash_field(&mut hasher, self.operation.tag().as_bytes());
        hash_list(&mut hasher, &self.refs);
        hash_list(&mut hasher, &self.args);
        hash_field(&mut hasher, self.hooks_dir.to_string_lossy().as_bytes());

        let mut sorted: Vec<&DetectedHook> = self.hooks.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
        hash_field(&mut hasher, &(sorted.len() as u64).to_le_bytes());
        for hook in sorted {
            hash_field(&mut hasher, hook.name.as_bytes());
            hash_field(&mut hasher, hook.path.to_string_lossy().as_bytes());
            hash_field(&mut hasher, hook.sha256.as_bytes());
            hash_field(&mut hasher, &hook.size_bytes.to_le_bytes());
        }
        hex::encode(hasher.finalize())
    }

    /// Mints a one-shot approval token bound to this exact request snapshot.
    #[must_use]
    pub fn approve_once(&self) -> HookApprovalToken {
        HookApprovalToken {
            binding_sha256: self.binding_sha256(),
            consumed: false,
        }
    }
}

/// One-shot approval token valid only for a single matching execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookApprovalToken {
    binding_sha256: String,
    consumed: bool,
}

impl HookApprovalToken {
    /// Returns the SHA-256 binding digest this token authorizes.
    #[must_use]
    pub fn binding_sha256(&self) -> &str {
        &self.binding_sha256
    }

    /// Returns whether this one-shot token has already been consumed.
    #[must_use]
    pub const fn is_consumed(&self) -> bool {
        self.consumed
    }
}

/// Decision returned when checking whether a Git operation's hooks are authorized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookApprovalDecision {
    Allow,
    RequireApproval(HookApprovalRequest),
    /// Approval was previously granted but is now stale or already consumed.
    StaleApproval(HookApprovalRequest),
    /// Hook state could not be safely verified below `FullAccess`.
    DenyAmbiguous(String),
}

/// Discovers active Git hooks for `operation` in `repo_dir`, respecting
/// `core.hooksPath`, linked worktrees, bare repositories and platform semantics.
#[must_use]
pub fn discover_hooks(repo_dir: &Path, operation: GitHookOperation) -> HookDiscoveryOutcome {
    if operation == GitHookOperation::ApiOnly {
        return HookDiscoveryOutcome::Verified(HookDiscovery {
            repo_common_dir: repo_dir.to_path_buf(),
            hooks_dir: PathBuf::new(),
            hooks: Vec::new(),
        });
    }

    let rev = match run_git(
        repo_dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-dir",
            "--is-bare-repository",
        ],
    ) {
        Ok(out) => out,
        Err(err) => return HookDiscoveryOutcome::Ambiguous(err),
    };
    let lines: Vec<&str> = rev.lines().collect();
    if lines.len() < 3 {
        return HookDiscoveryOutcome::Ambiguous(
            "unexpected git rev-parse output while resolving hooks".to_string(),
        );
    }
    let common_dir = canonical_or_raw(Path::new(lines[0].trim()));
    let git_dir = canonical_or_raw(Path::new(lines[1].trim()));
    let is_bare = lines[2].trim() == "true";

    let base_dir = if is_bare {
        git_dir
    } else {
        match run_git(repo_dir, &["rev-parse", "--show-toplevel"]) {
            Ok(top) => canonical_or_raw(Path::new(top.trim())),
            Err(err) => return HookDiscoveryOutcome::Ambiguous(err),
        }
    };

    let hooks_dir = match resolve_hooks_dir(repo_dir, &base_dir, &common_dir) {
        Ok(dir) => dir,
        Err(err) => return HookDiscoveryOutcome::Ambiguous(err),
    };

    let mut hooks = Vec::new();
    for &name in operation.candidate_hooks() {
        match inspect_hook_file(&hooks_dir.join(name), name) {
            Ok(Some(hook)) => hooks.push(hook),
            Ok(None) => {}
            Err(err) => return HookDiscoveryOutcome::Ambiguous(err),
        }
    }
    HookDiscoveryOutcome::Verified(HookDiscovery {
        repo_common_dir: common_dir,
        hooks_dir,
        hooks,
    })
}

/// Evaluates whether `operation` may proceed under `envelope`, revalidating and
/// consuming `token` when present.
#[must_use]
pub fn evaluate_hook_approval(
    envelope: &PermissionEnvelope,
    repo_dir: &Path,
    session_generation: u64,
    operation: GitHookOperation,
    refs: Vec<String>,
    args: Vec<String>,
    token: Option<&mut HookApprovalToken>,
) -> HookApprovalDecision {
    let discovery = match discover_hooks(repo_dir, operation) {
        HookDiscoveryOutcome::Verified(d) => d,
        HookDiscoveryOutcome::Ambiguous(reason) => {
            return if envelope.allow_git_hooks_without_prompt() {
                HookApprovalDecision::Allow
            } else {
                HookApprovalDecision::DenyAmbiguous(reason)
            };
        }
    };

    if discovery.hooks.is_empty() || envelope.allow_git_hooks_without_prompt() {
        return HookApprovalDecision::Allow;
    }

    let request = HookApprovalRequest {
        session_generation,
        repo_common_dir: discovery.repo_common_dir,
        operation,
        refs,
        args,
        hooks_dir: discovery.hooks_dir,
        hooks: discovery.hooks,
    };

    match token {
        Some(tok) if !tok.consumed && tok.binding_sha256 == request.binding_sha256() => {
            tok.consumed = true;
            HookApprovalDecision::Allow
        }
        Some(_) => HookApprovalDecision::StaleApproval(request),
        None => HookApprovalDecision::RequireApproval(request),
    }
}

fn resolve_hooks_dir(
    repo_dir: &Path,
    base_dir: &Path,
    common_dir: &Path,
) -> Result<PathBuf, String> {
    let mut cmd = git_command(repo_dir);
    cmd.args(["config", "--get", "--path", "core.hooksPath"]);
    let output = cmd
        .output()
        .map_err(|e| format!("failed to query core.hooksPath: {e}"))?;
    if output.status.success() {
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if raw.is_empty() {
            return Err("core.hooksPath resolved to an empty path".to_string());
        }
        let configured = PathBuf::from(raw);
        let resolved = if configured.is_absolute() {
            configured
        } else {
            base_dir.join(configured)
        };
        return Ok(canonical_or_raw(&resolved));
    }
    if output.status.code() == Some(1) {
        return Ok(canonical_or_raw(&common_dir.join("hooks")));
    }
    Err(format!(
        "git config core.hooksPath failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn inspect_hook_file(path: &Path, name: &str) -> Result<Option<DetectedHook>, String> {
    let sym_meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect hook {}: {e}", path.display())),
    };
    let meta = if sym_meta.file_type().is_symlink() {
        fs::metadata(path).map_err(|e| {
            format!(
                "dangling or unreadable hook symlink {}: {e}",
                path.display()
            )
        })?
    } else {
        sym_meta
    };

    if !meta.is_file() || !is_hook_executable(&meta) {
        return Ok(None);
    }
    if meta.len() > MAX_HOOK_BYTES {
        return Err(format!(
            "hook {} exceeds {} byte hashing limit",
            path.display(),
            MAX_HOOK_BYTES
        ));
    }

    let mut file =
        File::open(path).map_err(|e| format!("cannot read hook {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed reading hook {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_HOOK_BYTES {
            return Err(format!(
                "hook {} grew past {} byte hashing limit while reading",
                path.display(),
                MAX_HOOK_BYTES
            ));
        }
        hasher.update(&buf[..n]);
    }

    Ok(Some(DetectedHook {
        name: name.to_string(),
        path: canonical_or_raw(path),
        sha256: hex::encode(hasher.finalize()),
        size_bytes: total,
    }))
}

#[cfg(unix)]
fn is_hook_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_hook_executable(meta: &fs::Metadata) -> bool {
    meta.len() > 0
}

fn git_command(repo_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for key in SANITIZED_GIT_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.args([
        "-C",
        &repo_dir.to_string_lossy(),
        "-c",
        "protocol.allow=never",
        "-c",
        "core.fsmonitor=false",
    ]);
    cmd
}

fn run_git(repo_dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_command(repo_dir)
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn git: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_list(hasher: &mut Sha256, items: &[String]) {
    hash_field(hasher, &(items.len() as u64).to_le_bytes());
    for item in items {
        hash_field(hasher, item.as_bytes());
    }
}
