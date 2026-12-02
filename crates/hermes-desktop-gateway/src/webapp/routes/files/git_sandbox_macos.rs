use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustix::fs::AtFlags;

use super::fs::{fd_real_path, open_dir_walk_under, stat_id};
use super::git::PinnedRepo;
use super::git_sandbox::{apply_git_isolation, resolve_git_binary, SandboxedGit};
use super::roots::{blocked_entry, same_root_prefix, RefusedEntry};
use hermes_core::git::{GitRead, LazyFetchGuard};

// `/usr/bin/git` on macOS is an `xcselect` shim that forks and execs Xcode/CommandLineTools `git`,
// which may also invoke built-in `git` subcommands; Seatbelt retains fork/exec strictly under read-only
// toolchain prefixes while denying `network*`, all writes except `/dev/null`, and any `process-exec`
// under repository or refused trees. Pre- and post-execution descriptor checks narrow concurrent
// same-UID pathname swaps (an inherent CLI `git` same-UID boundary limitation).
const SEATBELT_PROLOGUE: &str = "(version 1)\n(deny default)\n(deny network*)\n(allow process-fork)\n(allow sysctl-read)\n(allow mach-lookup)\n(allow file-read-metadata)\n";

fn seatbelt_quote(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    Some(out)
}

fn append_seatbelt_denies(
    profile: &mut String,
    allowed: [&Path; 3],
    case_insensitive: bool,
    refused: &[RefusedEntry],
) -> Option<()> {
    for entry in refused {
        if !entry.path.is_absolute() || entry.path.parent().is_none() {
            continue;
        }
        let Some(q) = seatbelt_quote(&entry.path) else {
            if allowed
                .iter()
                .any(|p| same_root_prefix(&entry.path, p, case_insensitive))
            {
                return None;
            }
            continue;
        };
        profile.push_str(&format!(
            "(deny file-read* (subpath {q}))\n(deny process-exec (subpath {q}))\n"
        ));
    }
    Some(())
}

fn build_seatbelt_profile(
    git_bin: &Path,
    top_real: &Path,
    git_real: &Path,
    common_real: &Path,
    case_insensitive: bool,
    refused: &[RefusedEntry],
) -> Option<String> {
    let git_bin_dir = seatbelt_quote(git_bin.parent()?)?;
    let top_q = seatbelt_quote(top_real)?;
    let git_q = seatbelt_quote(git_real)?;
    let common_q = seatbelt_quote(common_real)?;
    let mut profile = format!(
        "{SEATBELT_PROLOGUE}(allow process-exec (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications/Xcode.app\") (subpath {git_bin_dir}))\n(allow file-map-executable (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications/Xcode.app\") (subpath {git_bin_dir}))\n(allow file-read* (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications/Xcode.app\") (subpath \"/private/var/db\") (literal \"/dev/null\") (literal \"/dev/urandom\") (subpath {git_bin_dir}) (subpath {top_q}) (subpath {git_q}) (subpath {common_q}))\n(allow file-write* (literal \"/dev/null\"))\n(deny process-exec (subpath {top_q}) (subpath {git_q}) (subpath {common_q}))\n"
    );
    append_seatbelt_denies(
        &mut profile,
        [top_real, git_real, common_real],
        case_insensitive,
        refused,
    )?;
    Some(profile)
}

fn verify_dir_reopen(
    repo: &PinnedRepo,
    fd: &OwnedFd,
    path: &Path,
    refused: &[RefusedEntry],
) -> Option<()> {
    let reopened = open_dir_walk_under(
        &*repo.root_fd,
        &repo.root,
        repo.case_insensitive,
        path,
        refused,
    )?;
    let st_orig = rustix::fs::fstat(fd).ok()?;
    let st_new = rustix::fs::fstat(&reopened).ok()?;
    (stat_id(&st_orig) == stat_id(&st_new)).then_some(())
}

fn verify_macos_dirs(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
) -> Option<(PathBuf, PathBuf, PathBuf, bool)> {
    let top_real = fd_real_path(&repo.top_fd)?;
    let git_real = fd_real_path(&repo.git_dir_fd)?;
    let common_real = fd_real_path(&repo.common_dir_fd)?;
    for p in [&top_real, &git_real, &common_real] {
        if !same_root_prefix(p, &repo.root, repo.case_insensitive)
            || blocked_entry(p, refused, repo.case_insensitive.then_some(true))
        {
            return None;
        }
    }
    let git_st = rustix::fs::fstat(&repo.git_dir_fd).ok()?;
    let common_st = rustix::fs::fstat(&repo.common_dir_fd).ok()?;
    let dot_git_ok = rustix::fs::statat(&repo.top_fd, ".git", AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|s| stat_id(&s) == stat_id(&git_st));
    let in_place_standard =
        dot_git_ok && stat_id(&git_st) == stat_id(&common_st) && git_real == top_real.join(".git");
    // Always re-verify `top_fd`, `git_dir_fd`, and `common_dir_fd` right before spawn; macOS
    // Seatbelt takes paths rather than `/proc/self/fd`, assuming no concurrent same-UID path swap.
    verify_dir_reopen(repo, &repo.top_fd, &top_real, refused)?;
    if !in_place_standard {
        verify_dir_reopen(repo, &repo.git_dir_fd, &git_real, refused)?;
        verify_dir_reopen(repo, &repo.common_dir_fd, &common_real, refused)?;
    }
    Some((top_real, git_real, common_real, in_place_standard))
}

pub(crate) fn build_sandboxed_command(
    guard: LazyFetchGuard,
    read: GitRead,
    drivers: &BTreeSet<String>,
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
) -> Option<SandboxedGit> {
    let sandbox_exec = Path::new("/usr/bin/sandbox-exec");
    if !sandbox_exec.is_file() {
        return None;
    }
    let git_bin = resolve_git_binary()?;
    let (top_real, git_real, common_real, in_place_standard) = verify_macos_dirs(repo, refused)?;
    let profile = build_seatbelt_profile(
        &git_bin,
        &top_real,
        &git_real,
        &common_real,
        repo.case_insensitive,
        refused,
    )?;
    let mut cmd = Command::new(sandbox_exec);
    cmd.arg("-p").arg(&profile).arg(&git_bin);
    apply_git_isolation(&mut cmd, guard, read, drivers);
    cmd.env("GIT_WORK_TREE", ".");
    if in_place_standard {
        cmd.env("GIT_DIR", ".git").env("GIT_COMMON_DIR", ".git");
    } else {
        cmd.env("GIT_DIR", &git_real)
            .env("GIT_COMMON_DIR", &common_real);
    }
    let top_raw = repo.top_fd.as_raw_fd();
    // SAFETY: runs post-fork before exec; `fchdir` is async-signal-safe.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(move || {
            if libc::fchdir(top_raw) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Some(SandboxedGit { cmd, _guard: None })
}
