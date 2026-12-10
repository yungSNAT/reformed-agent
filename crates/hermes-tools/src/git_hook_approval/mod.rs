//! Compare Git hook observations across a single approval attempt.
//!
//! A comparison cannot authorise execution. Files and configuration can change
//! between inspection and launch. Below FullAccess a caller must refuse to run
//! Git unless its own launch boundary enforces the approved inputs, even when
//! no hooks were observed. No such launcher is provided here.
//!
//! Inspect only in a trusted local environment or a sandbox that confines
//! filesystem and network access. Git itself reads repository indirection,
//! included configuration and environment settings before it reports paths.
//! If the caller cannot guarantee that boundary it must refuse inspection.

use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Instant;

use crate::git_checkpoint::limits::{run_git_bounded, CheckpointLimits, MAX_META_STDOUT_BYTES};

use hermes_core::authority::PermissionEnvelope;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

/// Maximum hook file size hashed for content pinning (2 MiB).
pub const MAX_HOOK_BYTES: u64 = 2 * 1024 * 1024;

const SANITIZED_GIT_ENV_KEYS: &[&str] = &[
    "GIT_CONFIG",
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

/// Operation shown to the approver and bound into the observation.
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
    /// Known file hooks to inspect. This list cannot constrain what Git executes.
    #[must_use]
    pub const fn candidate_hooks(self) -> &'static [&'static str] {
        // Merge, rebase and recursive commands can invoke other Git operations.
        // Conservatively inspect the union rather than inferring execution from a verb.
        match self {
            Self::ApiOnly => &[],
            _ => &[
                "applypatch-msg",
                "pre-applypatch",
                "post-applypatch",
                "pre-commit",
                "pre-merge-commit",
                "prepare-commit-msg",
                "commit-msg",
                "post-commit",
                "pre-rebase",
                "post-checkout",
                "post-merge",
                "pre-push",
                "post-rewrite",
                "post-index-change",
                "reference-transaction",
                "pre-auto-gc",
                "proc-receive",
                "pre-receive",
                "update",
                "post-receive",
                "post-update",
                "push-to-checkout",
                "sendemail-validate",
                "fsmonitor-watchman",
                "p4-changelist",
                "p4-prepare-changelist",
                "p4-post-changelist",
                "p4-pre-submit",
            ],
        }
    }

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
    pub git: PathBuf,
    pub cwd: PathBuf,
    /// The resolved worktree can differ from the invocation directory. Bare repositories have none.
    pub worktree: Option<PathBuf>,
    pub git_dir: PathBuf,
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

/// Display the complete serialized request before recording consent. Only
/// discovery can construct a request and its fields cannot be edited in place.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct HookApprovalRequest {
    session_id: String,
    session_generation: u64,
    git: PathBuf,
    cwd: PathBuf,
    worktree: Option<PathBuf>,
    git_dir: PathBuf,
    repo_common_dir: PathBuf,
    operation: GitHookOperation,
    refs: Vec<String>,
    args: Vec<String>,
    hooks_dir: PathBuf,
    hooks: Vec<DetectedHook>,
}

impl HookApprovalRequest {
    /// Computes a deterministic SHA-256 digest binding every field of this request.
    #[must_use]
    pub fn binding_sha256(&self) -> String {
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, b"v4");
        hash_field(&mut hasher, self.session_id.as_bytes());
        hash_field(&mut hasher, &self.session_generation.to_le_bytes());
        // A canonical worktree is absolute, so the empty path identifies a bare repository.
        let worktree = self.worktree.as_deref().unwrap_or(Path::new(""));
        for path in [
            &self.git,
            &self.cwd,
            worktree,
            &self.git_dir,
            &self.repo_common_dir,
        ] {
            hash_field(&mut hasher, path.as_os_str().as_encoded_bytes());
        }
        hash_field(&mut hasher, self.operation.tag().as_bytes());
        hash_list(&mut hasher, &self.refs);
        hash_list(&mut hasher, &self.args);
        hash_field(&mut hasher, self.hooks_dir.as_os_str().as_encoded_bytes());

        let mut sorted: Vec<&DetectedHook> = self.hooks.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
        hash_field(&mut hasher, &(sorted.len() as u64).to_le_bytes());
        for hook in sorted {
            hash_field(&mut hasher, hook.name.as_bytes());
            hash_field(&mut hasher, hook.path.as_os_str().as_encoded_bytes());
            hash_field(&mut hasher, hook.sha256.as_bytes());
            hash_field(&mut hasher, &hook.size_bytes.to_le_bytes());
        }
        hex::encode(hasher.finalize())
    }

    /// Record the observation displayed to the approver. The trusted caller
    /// is responsible for obtaining consent. This receipt grants no authority.
    #[must_use]
    pub fn approve_once(self) -> HookApprovalToken {
        HookApprovalToken(self.binding_sha256())
    }
}

/// An observation can be compared once, including on a failed attempt.
///
/// ```compile_fail
/// fn duplicate(t: hermes_tools::git_hook_approval::HookApprovalToken) {
///     let _ = t.clone();
/// }
/// ```
#[derive(Debug)]
pub struct HookApprovalToken(String);

/// Only FullAccess waives the prompt. No observation permits launching Git.
#[derive(Debug, PartialEq, Eq)]
pub enum HookApprovalDecision {
    FullAccess,
    NoGitRequested,
    NoHooksObserved,
    MatchedSnapshot,
    RequireApproval(HookApprovalRequest),
    /// Approval was previously granted but no longer matches.
    StaleApproval(HookApprovalRequest),
    /// Hook state could not be safely verified below `FullAccess`.
    DenyAmbiguous(String),
}

/// The caller must supply its trusted absolute Git executable. Never search
/// for a program in the repository or accept an executable from a request.
#[derive(Clone, Copy)]
pub struct GitContext<'a> {
    /// Stable, unique identity supplied by the session owner.
    pub session_id: &'a str,
    pub git: &'a Path,
    pub repo: &'a Path,
}

/// Inspect file hooks only. Refuse an effective configured hook, including
/// hooks from included config files, even when the hooks directory is empty.
#[must_use]
pub fn discover_hooks(ctx: GitContext<'_>, operation: GitHookOperation) -> HookDiscoveryOutcome {
    match discover_hooks_inner(ctx, operation) {
        Ok(discovery) => HookDiscoveryOutcome::Verified(discovery),
        Err(reason) => HookDiscoveryOutcome::Ambiguous(reason),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    let path = path
        .canonicalize()
        .map_err(|err| format!("cannot resolve {}: {err}", path.display()))?;
    if path.to_str().is_none_or(|p| p.contains(['\r', '\n'])) {
        return Err("cannot represent Git path unambiguously".into());
    }
    Ok(path)
}

fn discover_hooks_inner(
    ctx: GitContext<'_>,
    operation: GitHookOperation,
) -> Result<HookDiscovery, String> {
    if !ctx.git.is_absolute() || operation == GitHookOperation::ApiOnly {
        return Err(
            "hook discovery requires an absolute Git executable and a Git operation".into(),
        );
    }
    let git = canonical(ctx.git)?;
    let cwd = canonical(ctx.repo)?;
    let ctx = GitContext {
        session_id: ctx.session_id,
        git: &git,
        repo: &cwd,
    };
    let configured = inspect_git(
        ctx,
        &[
            "config",
            "--includes",
            "--name-only",
            "--get-regexp",
            r"^hook\.",
        ],
    )?;
    if configured.status.code() != Some(1)
        || !configured.stdout.is_empty()
        || !configured.stderr.is_empty()
    {
        return Err("configured hooks are present or could not be ruled out".into());
    }
    let rev = run_git(
        ctx,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-dir",
            "--is-bare-repository",
        ],
    )?;
    let (common_dir, git_dir, is_bare) = parse_rev_parse_dirs(&rev)?;
    let worktree = if is_bare {
        None
    } else {
        Some(canonical(single_path(&run_git(
            ctx,
            &["rev-parse", "--show-toplevel"],
        )?)?)?)
    };
    let base_dir = worktree.as_deref().unwrap_or(&git_dir);
    let hooks_dir = resolve_hooks_dir(ctx, base_dir, &common_dir)?;
    check_hooks_dir(&hooks_dir)?;
    let mut hooks = Vec::new();
    for &name in operation.candidate_hooks() {
        #[cfg(windows)]
        if hooks_dir
            .join(format!("{name}.exe"))
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err(format!("unsupported executable hook alias: {name}.exe"));
        }
        if let Some(hook) = inspect_hook_file(&hooks_dir.join(name), name)? {
            hooks.push(hook);
        }
    }
    Ok(HookDiscovery {
        git,
        cwd,
        worktree,
        git_dir,
        repo_common_dir: common_dir,
        hooks_dir,
        hooks,
    })
}

/// Compare the current observation with the approved one. Taking the receipt
/// by value consumes it even if discovery fails or the binding has changed.
/// Supply only arguments after the subcommand. Global options may change the
/// inspected context. No arguments supplied here are ever executed.
#[must_use]
pub fn evaluate_hook_approval(
    envelope: &PermissionEnvelope,
    ctx: GitContext<'_>,
    session_generation: u64,
    operation: GitHookOperation,
    refs: Vec<String>,
    args: Vec<String>,
    token: Option<HookApprovalToken>,
) -> HookApprovalDecision {
    if operation == GitHookOperation::ApiOnly {
        return HookApprovalDecision::NoGitRequested;
    }
    if envelope.allow_git_hooks_without_prompt() {
        return HookApprovalDecision::FullAccess;
    }
    if ctx.session_id.is_empty()
        || args.iter().any(|arg| {
            arg.contains('\0')
                // After the commit subcommand these options reuse a message.
                || (operation != GitHookOperation::Commit
                    && (arg.starts_with("-c") || arg.starts_with("-C")))
                || matches!(
                    arg.split('=').next(),
                    Some(
                        "--git-dir"
                            | "--work-tree"
                            | "--namespace"
                            | "--config-env"
                            | "--exec-path"
                            | "--bare"
                            | "--super-prefix"
                            | "--attr-source"
                    )
                )
        })
    {
        return HookApprovalDecision::DenyAmbiguous(
            "missing session or unsupported Git arguments".into(),
        );
    }
    let discovery = match discover_hooks(ctx, operation) {
        HookDiscoveryOutcome::Verified(d) => d,
        HookDiscoveryOutcome::Ambiguous(reason) => {
            return HookApprovalDecision::DenyAmbiguous(reason);
        }
    };
    if discovery.hooks.is_empty() && token.is_none() {
        return HookApprovalDecision::NoHooksObserved;
    }
    let request = HookApprovalRequest {
        session_id: ctx.session_id.to_owned(),
        session_generation,
        git: discovery.git,
        cwd: discovery.cwd,
        worktree: discovery.worktree,
        git_dir: discovery.git_dir,
        repo_common_dir: discovery.repo_common_dir,
        operation,
        refs,
        args,
        hooks_dir: discovery.hooks_dir,
        hooks: discovery.hooks,
    };

    match token {
        Some(tok) if tok.0 == request.binding_sha256() => HookApprovalDecision::MatchedSnapshot,
        Some(_) => HookApprovalDecision::StaleApproval(request),
        None => HookApprovalDecision::RequireApproval(request),
    }
}

fn resolve_hooks_dir(
    ctx: GitContext<'_>,
    base_dir: &Path,
    common_dir: &Path,
) -> Result<PathBuf, String> {
    let output = inspect_git(
        ctx,
        &[
            "config",
            "--includes",
            "--null",
            "--get",
            "--path",
            "core.hooksPath",
        ],
    )?;
    if !output.stderr.is_empty() {
        return Err("cannot resolve core.hooksPath without diagnostics".into());
    }
    if output.status.success() {
        let raw = std::str::from_utf8(&output.stdout).map_err(|_| "non-UTF-8 hooks path")?;
        let path = raw
            .strip_suffix('\0')
            .filter(|p| !p.is_empty() && !p.contains(['\0', '\r', '\n']))
            .ok_or("empty or malformed core.hooksPath")?;
        let dir = base_dir.join(path);
        #[cfg(windows)]
        if !matches!(dir.components().next(), Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
            || !dir.is_absolute()
        {
            return Err("unsupported Windows hooks directory".into());
        }
        return Ok(dir);
    }
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(common_dir.join("hooks"));
    }
    Err("git config core.hooksPath failed".into())
}

// Refuse redirected ancestors before opening a hook. This check can race,
// so it is only a diagnostic inside the caller's trusted inspection boundary.
fn check_hooks_dir(dir: &Path) -> Result<(), String> {
    let mut path = PathBuf::new();
    for component in dir.components() {
        if component == std::path::Component::ParentDir {
            return Err("parent traversal in hooks directory".into());
        }
        path.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        if !meta.is_dir() {
            return Err("hooks directory contains a link or non-directory".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("hooks directory contains a reparse point".into());
            }
        }
    }
    Ok(())
}

fn inspect_hook_file(path: &Path, name: &str) -> Result<Option<DetectedHook>, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot open hook {}: {e}", path.display())),
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("hook {} is not a regular file", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("hook is a reparse point".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Ok(None);
        }
    }
    let mut reader = file.take(MAX_HOOK_BYTES.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("failed reading hook {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_HOOK_BYTES {
            return Err(format!(
                "hook {} exceeds {} byte hashing limit",
                path.display(),
                MAX_HOOK_BYTES
            ));
        }
        hasher.update(&buf[..n]);
    }

    Ok(Some(DetectedHook {
        name: name.to_string(),
        path: path.to_path_buf(),
        sha256: hex::encode(hasher.finalize()),
        size_bytes: total,
    }))
}

fn git_command(ctx: GitContext<'_>) -> Command {
    let mut cmd = Command::new(ctx.git);
    cmd.current_dir(ctx.repo);
    for key in SANITIZED_GIT_ENV_KEYS {
        cmd.env_remove(key);
    }
    #[cfg(test)]
    tests::isolate_git(&mut cmd);
    cmd.args(["-c", "protocol.allow=never", "-c", "core.fsmonitor=false"]);
    cmd
}

fn inspect_git(ctx: GitContext<'_>, args: &[&str]) -> Result<Output, String> {
    let mut cmd = git_command(ctx);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let deadline = Instant::now() + CheckpointLimits::default().command_timeout;
    run_git_bounded(cmd, None, deadline, MAX_META_STDOUT_BYTES).map_err(|e| e.to_string())
}

fn run_git(ctx: GitContext<'_>, args: &[&str]) -> Result<String, String> {
    let output = inspect_git(ctx, args)?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err("unable to establish repository identity".into());
    }
    String::from_utf8(output.stdout).map_err(|_| "non-UTF-8 repository path".into())
}

fn single_path(raw: &str) -> Result<&Path, String> {
    if raw.contains('\r') {
        return Err("ambiguous carriage return in Git path".into());
    }
    let mut lines = raw.lines();
    match (lines.next(), lines.next()) {
        (Some(path), None) if Path::new(path).is_absolute() => Ok(Path::new(path)),
        _ => Err("expected one absolute Git path".into()),
    }
}

fn parse_rev_parse_dirs(rev: &str) -> Result<(PathBuf, PathBuf, bool), String> {
    let mut lines = rev.split_terminator('\n');
    let common = single_path(lines.next().unwrap_or_default())?;
    let git_dir = single_path(lines.next().unwrap_or_default())?;
    let bare = match (lines.next(), lines.next()) {
        (Some("true"), None) => true,
        (Some("false"), None) => false,
        _ => return Err("unexpected git rev-parse output while resolving hooks".into()),
    };
    Ok((canonical(common)?, canonical(git_dir)?, bare))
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
