// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Credential file protection — prevents tools from reading or writing
//! sensitive credential files, and scans content for leaked secrets.
//!
//! Requirement 22.3

mod config_guard;
mod file_identity;
mod path_rules;
mod secrets;
mod stores;
mod write_deny;

pub(crate) use config_guard::check_agent_config_write;
pub use secrets::{detect_added_secret, detect_secrets};
pub use stores::ProtectedPaths;
#[cfg(test)]
pub(crate) use write_deny::guard_calls;

use std::path::{Path, PathBuf};

use hermes_core::ToolError;

use path_rules::{
    account_homes, expand_home, is_protected_file_with_extra, is_pseudo_fs_write, path_forms,
    root_forms, store_key,
};
use stores::{profile_homes, StoreScope};
use write_deny::{is_expanded_write_denied, judge_write};

#[cfg(all(test, target_os = "linux"))]
use file_identity::TEST_LINUX_MOUNTINFO;
#[cfg(test)]
use file_identity::{
    decode_mountinfo_path, linux_single_link_alias, macos_single_link_alias,
    may_have_single_link_alias, parse_linux_mounts, windows_single_link_alias, SUBTREE_DIRS_READ,
};
#[cfg(test)]
use path_rules::{fold_dots, is_windows_device_form, resolve_components};
#[cfg(test)]
use stores::{collect_profile_homes, credential_stores, is_profile_name};
#[cfg(test)]
use write_deny::strip_windows_disk_prefix;

// ---------------------------------------------------------------------------
// CredentialGuard
// ---------------------------------------------------------------------------

/// Guards against reading or writing credential files and content containing secrets.
#[derive(Debug, Clone)]
pub struct CredentialGuard {
    /// Additional file name patterns to protect (case-insensitive glob).
    extra_protected_names: Vec<String>,
    /// If true, also block writes that contain detected secrets.
    scan_content: bool,
}

impl CredentialGuard {
    /// Create a new guard with default protected patterns and content scanning enabled.
    pub fn new() -> Self {
        Self {
            extra_protected_names: Vec::new(),
            scan_content: true,
        }
    }

    /// Create a guard that only checks file paths, not content.
    pub fn path_only() -> Self {
        Self {
            extra_protected_names: Vec::new(),
            scan_content: false,
        }
    }

    /// Add an extra protected file name pattern.
    pub fn with_extra_protected_name(mut self, name: &str) -> Self {
        self.extra_protected_names.push(name.to_lowercase());
        self
    }

    /// Check whether a file path refers to a protected credential file.
    pub fn is_protected_file(&self, path: &Path) -> bool {
        is_protected_file_with_extra(path, &self.extra_protected_names)
    }

    /// Check whether reading a file is allowed.
    ///
    /// Returns `Err(ToolError)` if the file is a protected credential file.
    pub fn check_read_access(&self, path: &Path) -> Result<(), ToolError> {
        if self.is_protected_file(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Access denied: '{}' is a protected credential file",
                path.display()
            )));
        }
        Ok(())
    }

    /// Checks path rules and (when enabled) scans `fragment` for secrets,
    /// without reading an existing agent configuration file. Patch callers
    /// invoke this as a pre-check and then enforce whole-file `tool_guard`
    /// protection via [`check_agent_config_write`] before committing.
    pub(crate) fn check_patch_write_access(
        &self,
        path: &Path,
        fragment: &str,
    ) -> Result<(), ToolError> {
        if is_pseudo_fs_write(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: '{}' is a device or kernel pseudo-filesystem path. \
                 Use the terminal tool if you need to write to a device or kernel file.",
                path.display()
            )));
        }
        if is_write_denied(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: '{}' is a protected system or credential path",
                path.display()
            )));
        }

        // Check path first
        if self.is_protected_file(path) {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: '{}' is a protected credential file",
                path.display()
            )));
        }

        // Optionally scan content for secrets
        if self.scan_content {
            if let Some(detection) = detect_secrets(fragment) {
                return Err(ToolError::ExecutionFailed(format!(
                    "Write denied: content contains detected secret ({detection})"
                )));
            }
        }

        Ok(())
    }

    /// Check whether writing to a file is allowed.
    ///
    /// Returns `Err(ToolError)` if the target is a protected file, if the
    /// content contains detectable secrets (when content scanning is enabled),
    /// or if the write modifies `security.tool_guard` in an agent config file.
    pub fn check_write_access(&self, path: &Path, content: &str) -> Result<(), ToolError> {
        self.check_patch_write_access(path, content)?;
        config_guard::check_agent_config_write_on_disk(path, Some(content))
    }
}

impl Default for CredentialGuard {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Standalone helper functions
// ---------------------------------------------------------------------------

/// Check whether a file path refers to a protected credential file
/// (using the built-in pattern list only).
pub fn is_protected_file(path: &Path) -> bool {
    is_protected_file_with_extra(path, &[])
}

/// Check whether a file path is write-denied even if it is not a credential
/// file by name. This covers sensitive system files, shell profiles, package
/// manager credentials, Git's global configuration, the active Hermes home's
/// stores and the configured OAuth store. The path is
/// judged where the local backend writes it (`local_write_path`).
///
/// This guards the file tools only: the terminal tool (redirects, `cp`, `mv`,
/// `ln`) is outside it, as upstream's rule is defence in depth, not a boundary.
///
/// shortcut: the path is judged before the write, not at it, so a symlink
/// swapped in between is followed. Closing that needs the write itself to
/// open each component without following links (`openat` with `O_NOFOLLOW`).
pub fn is_write_denied(path: &Path) -> bool {
    let safe_root = std::env::var_os("HERMES_WRITE_SAFE_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    judge_write(path, safe_root.as_deref(), StoreScope::All)
}

/// `is_write_denied` without the `HERMES_WRITE_SAFE_ROOT` sandbox, for a
/// writer outside the file tools that follows a link a model could plant
/// (the memory tool): the safe root confines the file tools only.
pub fn is_link_target_write_denied(path: &Path) -> bool {
    judge_write(path, None, StoreScope::All)
}

/// Like [`is_link_target_write_denied`], omitting only the literal `cron`
/// prefix of `allow_cron_output_under` so `DiskCleanup` can still enforce
/// symlink targets, `HERMES_AUTH_FILE` and every other store rule.
pub(crate) fn is_link_target_write_denied_allowing_cron_output(
    path: &Path,
    allow_cron_output_under: Option<&Path>,
) -> bool {
    judge_write(
        path,
        None,
        allow_cron_output_under.map_or(StoreScope::All, StoreScope::AllowCronOutputUnder),
    )
}

/// `path` as an absolute path where the local backend writes it
/// (`resolve_path` in hermes-environments): `~` is `HOME`, else
/// `USERPROFILE`, skipping an empty value, and another relative path sits
/// under a non-empty `TERMINAL_CWD`, else under the process folder. On Windows
/// a Git Bash path (`/c/x`, `/tmp/x`) is the file that shell finds there. A tool
/// that writes a file itself takes its path from here, so it judges and
/// writes one file. None for a `~user` path, which `is_write_denied` refuses.
pub fn local_write_path(path: &Path) -> Option<PathBuf> {
    let named = path.to_str().map(hermes_core::windows_shell::host_path);
    let path = named.as_deref().map_or(path, Path::new);
    let terminal_cwd = std::env::var_os("TERMINAL_CWD").filter(|cwd| !cwd.is_empty());
    let path = match terminal_cwd {
        Some(cwd) if path.is_relative() && !path.to_string_lossy().starts_with('~') => {
            PathBuf::from(cwd).join(path)
        }
        _ => path.to_path_buf(),
    };
    let path = expand_home(&path, hermes_config::paths::env_home_dir().as_deref())?;
    Some(std::path::absolute(&path).unwrap_or(path))
}

/// Root-injected form for deterministic tests and callers that already know
/// the active profile/home roots.
pub fn is_write_denied_with_roots(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
) -> bool {
    is_write_denied_with_roots_and_safe_root(path, home, hermes_home, None)
}

/// Root-injected form including the optional `HERMES_WRITE_SAFE_ROOT` sandbox.
/// Static system and credential denies always win over the safe-root allowance.
pub fn is_write_denied_with_roots_and_safe_root(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    safe_root: Option<&Path>,
) -> bool {
    match expand_home(path, home) {
        Some(expanded) => is_expanded_write_denied(
            &expanded,
            home,
            hermes_home,
            None,
            safe_root,
            StoreScope::All,
        ),
        None => true,
    }
}

/// Like [`is_write_denied_with_roots`], omitting only the literal `cron`
/// prefix of `allow_cron_output_under`.
pub(crate) fn is_write_denied_with_roots_allowing_cron_output(
    path: &Path,
    home: Option<&Path>,
    hermes_home: Option<&Path>,
    allow_cron_output_under: Option<&Path>,
) -> bool {
    match expand_home(path, home) {
        Some(expanded) => is_expanded_write_denied(
            &expanded,
            home,
            hermes_home,
            None,
            None,
            allow_cron_output_under.map_or(StoreScope::All, StoreScope::AllowCronOutputUnder),
        ),
        None => true,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    include!("credential_guard/tests.rs");

    /// The loopback share names a local file under a path the path rules do
    /// not know. Check the ordinary name on every Windows runner and both names
    /// wherever the administrative share is reachable.
    #[cfg(windows)]
    #[test]
    fn write_deny_refuses_a_protected_file_through_the_loopback_share() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let hermes_home = tmp.path().join("profile");
        let deep = home.join(".ssh").join("a/b/c/d/e");
        std::fs::create_dir_all(&deep).expect("ssh deep");
        std::fs::create_dir_all(&hermes_home).expect("profile");
        std::fs::write(hermes_home.join(".env"), "x").expect("env");
        std::fs::write(home.join(".ssh").join("authorized_keys"), "x").expect("keys");
        std::fs::write(deep.join("id_ed25519"), "x").expect("deep key");
        for local in [
            hermes_home.join(".env"),
            home.join(".ssh").join("authorized_keys"),
            deep.join("id_ed25519"),
            // Exercise the unavailable path even on hosts with a working share.
            deep.join("not-created"),
        ] {
            let name = local.to_string_lossy();
            let (drive, rest) = name.split_once(":\\").expect("tempdir has a drive letter");
            let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
            let reachable_share = share.is_file().then_some(share.as_path());
            for path in std::iter::once(local.as_path()).chain(reachable_share) {
                assert!(is_write_denied_with_roots(
                    path,
                    Some(&home),
                    Some(&hermes_home),
                ));
            }
        }
    }

    #[test]
    fn write_deny_refuses_a_hard_link_to_a_protected_file_under_another_name() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let hermes_home = home.join(".hermes");
        let elsewhere = tmp.path().join("work");
        for dir in [
            hermes_home.join("auth"),
            home.join(".ssh"),
            home.join(".claude"),
            elsewhere.clone(),
        ] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        for (index, protected) in [
            hermes_home.join(".env"),
            hermes_home.join("auth").join("tokens.json"),
            home.join(".ssh").join("id_ed25519"),
            home.join(".bashrc"),
            home.join(".claude").join(".credentials.json"),
        ]
        .iter()
        .enumerate()
        {
            std::fs::write(protected, "x").expect("protected file");
            let alias = elsewhere.join(format!("notes-{index}.txt"));
            std::fs::hard_link(protected, &alias).expect("hard link");
            let p_disp = protected.display();
            assert!(
                is_write_denied_with_roots(&alias, Some(&home), Some(&hermes_home)),
                "a hard link to {p_disp} was writable"
            );
        }

        // A multiply-linked file that is no protected file stays writable.
        let plain = elsewhere.join("plain.txt");
        std::fs::write(&plain, "x").expect("plain");
        std::fs::hard_link(&plain, elsewhere.join("plain-2.txt")).expect("plain link");
        assert!(!is_write_denied_with_roots(
            &plain,
            Some(&home),
            Some(&hermes_home)
        ));
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;

    #[test]
    fn test_check_write_access_blocked_content() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let guard = CredentialGuard::new();
        // Contains an API key pattern
        assert!(guard
            .check_write_access(
                Path::new("config.txt"),
                "OPENAI_API_KEY=sk-abc123def456ghi789jkl012mno345"
            )
            .is_err());
        // Contains a private key
        assert!(guard
            .check_write_access(
                Path::new("notes.txt"),
                "-----BEGIN PRIVATE KEY-----\nMIIEvgABCD\n-----END PRIVATE KEY-----"
            )
            .is_err());
    }

    #[test]
    fn test_check_write_access_allowed() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let guard = CredentialGuard::new();
        assert!(guard
            .check_write_access(Path::new("output.txt"), "Hello world")
            .is_ok());
        assert!(guard
            .check_write_access(Path::new("main.rs"), "fn main() {}")
            .is_ok());
    }

    #[test]
    fn test_path_only_guard() {
        let _lock = hermes_config::managed_gateway::test_lock::lock();
        let guard = CredentialGuard::path_only();
        // Path check still works
        assert!(guard.check_read_access(Path::new(".env")).is_err());
        // But content scanning is disabled
        assert!(guard
            .check_write_access(
                Path::new("output.txt"),
                "OPENAI_API_KEY=sk-abc123def456ghi789jkl012mno345"
            )
            .is_ok());
    }

    #[test]
    fn test_detect_secrets() {
        assert!(detect_secrets("sk-abc123def456ghi789jkl012mno345").is_some());
        assert!(detect_secrets("-----BEGIN PRIVATE KEY-----\nMIIEvg").is_some());
        assert!(detect_secrets("password = hunter2").is_some());
        assert!(detect_secrets("api_key = 1234567890abcdef").is_some());
        assert!(detect_secrets("AKIA1234567890ABCDEF").is_some());
        assert!(detect_secrets("123456789:ABCDEFGHIJKLMNOPQRSTUVWXYZabcd1234").is_some());
        assert!(detect_secrets("Hello, world!").is_none());
        assert!(detect_secrets("fn main() { println!(\"hello\"); }").is_none());
    }

    #[test]
    fn test_detect_added_secret_and_protected_paths_merge() {
        let sample = format!("sk-{}", "a".repeat(24));
        assert_eq!(detect_added_secret(&sample, &sample), None);
        assert_eq!(
            detect_added_secret(&sample, &format!("{sample}\n{sample}")),
            Some("API key (sk-)")
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let extra_home = tmp.path().join("extra");
        std::fs::create_dir_all(&extra_home).expect("extra");
        let before = guard_calls();
        let protected = ProtectedPaths::with_roots(None, None).and_hermes_home(&extra_home);
        assert!(protected.contains(&extra_home.join(".env")));
        assert!(guard_calls() > before);
    }
}
