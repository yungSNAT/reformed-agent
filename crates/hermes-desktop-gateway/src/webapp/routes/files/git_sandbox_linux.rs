use std::collections::BTreeSet;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use rustix::fs::{FileType, Mode, OFlags};

use super::fs::{fd_real_path, stat_id};
use super::git::PinnedRepo;
use super::git_sandbox::{apply_git_isolation, resolve_git_binary, syscall_ok, SandboxedGit};
use super::roots::{any_ancestor_refused_id, blocked_entry, same_root_prefix, RefusedEntry};
use hermes_core::git::{GitRead, LazyFetchGuard};

const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1 << 0;
const LANDLOCK_RULE_PATH_BENEATH: libc::c_uint = 1;
const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;
const ACCESS_READ_EXEC_DIR: u64 = (1 << 0) | (1 << 2) | (1 << 3);
const ACCESS_READ_EXEC_FILE: u64 = (1 << 0) | (1 << 2);
const ACCESS_READ_FILE: u64 = 1 << 2;
const ACCESS_DEV_NULL: u64 = (1 << 1) | (1 << 2) | LANDLOCK_ACCESS_FS_TRUNCATE;
const ACCESS_REPO_DIR: u64 = (1 << 2) | (1 << 3);
pub(crate) const LANDLOCK_HANDLED_FS_V1: u64 = (1 << 13) - 1;
pub(crate) const LANDLOCK_HANDLED_FS_V2: u64 = (1 << 14) - 1;
pub(crate) const LANDLOCK_HANDLED_FS_V3: u64 = (1 << 15) - 1;
pub(crate) const LANDLOCK_HANDLED_NET_V4: u64 = (1 << 0) | (1 << 1);

#[repr(C)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

#[repr(C, packed)]
struct LandlockPathBeneathAttr {
    allowed_access: u64,
    parent_fd: libc::c_int,
}

fn add_landlock_fd(ruleset: &OwnedFd, fd: impl AsFd, access: u64) -> Option<()> {
    let attr = LandlockPathBeneathAttr {
        allowed_access: access,
        parent_fd: fd.as_fd().as_raw_fd(),
    };
    // SAFETY: `ruleset` and `parent_fd` are valid open descriptors and `attr` is initialized.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            LANDLOCK_RULE_PATH_BENEATH,
            &attr as *const LandlockPathBeneathAttr,
            0 as libc::c_uint,
        )
    };
    (rc == 0).then_some(())
}

pub(crate) fn allow_system_path(
    ruleset: &OwnedFd,
    path: &Path,
    dir_acc: u64,
    file_acc: u64,
) -> Option<()> {
    let fd = match rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => return Some(()),
        Err(_) => return None,
    };
    let st = rustix::fs::fstat(&fd).ok()?;
    let access = if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
        dir_acc
    } else {
        file_acc
    };
    add_landlock_fd(ruleset, &fd, access)
}

const SYSTEM_RUNTIME_PATHS: [&str; 8] = [
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
];

pub(crate) fn allow_runtime_paths_masked(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[&str],
    dev_null: &Path,
    dev_urandom: &Path,
    fs_mask: u64,
) -> Option<()> {
    for sys in sys_paths {
        allow_system_path(
            ruleset,
            Path::new(sys),
            ACCESS_READ_EXEC_DIR & fs_mask,
            ACCESS_READ_EXEC_FILE & fs_mask,
        )?;
    }
    allow_system_path(
        ruleset,
        git_bin,
        ACCESS_READ_EXEC_DIR & fs_mask,
        ACCESS_READ_EXEC_FILE & fs_mask,
    )?;
    if let Some(core) = git_bin
        .parent()
        .and_then(Path::parent)
        .map(|prefix| prefix.join("libexec/git-core"))
        .filter(|dir| dir.is_dir())
    {
        let (dir_acc, file_acc) = (
            ACCESS_READ_EXEC_DIR & fs_mask,
            ACCESS_READ_EXEC_FILE & fs_mask,
        );
        allow_system_path(ruleset, &core, dir_acc, file_acc)?;
    }
    for (dev, access) in [
        (dev_null, ACCESS_DEV_NULL & fs_mask),
        (dev_urandom, ACCESS_READ_FILE & fs_mask),
    ] {
        allow_system_path(ruleset, dev, access, access)?;
    }
    Some(())
}

#[cfg(test)]
pub(crate) fn allow_runtime_paths_with(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[&str],
    dev_null: &Path,
    dev_urandom: &Path,
) -> Option<()> {
    allow_runtime_paths_masked(
        ruleset,
        git_bin,
        sys_paths,
        dev_null,
        dev_urandom,
        LANDLOCK_HANDLED_FS_V1,
    )
}

fn allow_runtime_paths(ruleset: &OwnedFd, git_bin: &Path, fs_mask: u64) -> Option<()> {
    allow_runtime_paths_masked(
        ruleset,
        git_bin,
        &SYSTEM_RUNTIME_PATHS,
        Path::new("/dev/null"),
        Path::new("/dev/urandom"),
        fs_mask,
    )
}

pub(crate) fn ruleset_spec_for_abi(abi: i64) -> Option<(u64, u64, usize)> {
    match abi {
        ..=0 => None,
        1 => Some((LANDLOCK_HANDLED_FS_V1, 0, std::mem::size_of::<u64>())),
        2 => Some((LANDLOCK_HANDLED_FS_V2, 0, std::mem::size_of::<u64>())),
        3 => Some((LANDLOCK_HANDLED_FS_V3, 0, std::mem::size_of::<u64>())),
        _ => Some((
            LANDLOCK_HANDLED_FS_V3,
            LANDLOCK_HANDLED_NET_V4,
            std::mem::size_of::<LandlockRulesetAttr>(),
        )),
    }
}

pub(crate) fn landlock_abi() -> i64 {
    // SAFETY: `LANDLOCK_CREATE_RULESET_VERSION` queries the kernel ABI version with null attr.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<LandlockRulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        ) as i64
    }
}

pub(crate) fn create_ruleset_with_spec(
    git_bin: &Path,
    repo: &PinnedRepo,
    handled_access_fs: u64,
    handled_access_net: u64,
    attr_size: usize,
) -> Option<OwnedFd> {
    let attr = LandlockRulesetAttr {
        handled_access_fs,
        handled_access_net,
    };
    // SAFETY: `attr` is initialized and `attr_size` matches the selected Landlock ABI layout.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const LandlockRulesetAttr,
            attr_size,
            0 as libc::c_uint,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a newly created descriptor from `landlock_create_ruleset`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ruleset = unsafe { OwnedFd::from_raw_fd(raw as libc::c_int) };
    allow_runtime_paths(&ruleset, git_bin, handled_access_fs)?;
    add_landlock_fd(&ruleset, &repo.top_fd, ACCESS_REPO_DIR)?;
    add_landlock_fd(&ruleset, &repo.git_dir_fd, ACCESS_REPO_DIR)?;
    let git_st = rustix::fs::fstat(&repo.git_dir_fd).ok()?;
    let common_st = rustix::fs::fstat(&repo.common_dir_fd).ok()?;
    if stat_id(&git_st) != stat_id(&common_st) {
        add_landlock_fd(&ruleset, &repo.common_dir_fd, ACCESS_REPO_DIR)?;
    }
    Some(ruleset)
}

#[cfg(test)]
pub(crate) fn create_ruleset_with_access(
    git_bin: &Path,
    repo: &PinnedRepo,
    handled_access_fs: u64,
) -> Option<OwnedFd> {
    create_ruleset_with_spec(
        git_bin,
        repo,
        handled_access_fs,
        0,
        std::mem::size_of::<u64>(),
    )
}

pub(crate) fn create_ruleset_for_abi(
    git_bin: &Path,
    repo: &PinnedRepo,
    max_abi: i64,
) -> Option<(OwnedFd, u64)> {
    [4, 3, 2, 1]
        .into_iter()
        .filter(|&v| v <= max_abi)
        .filter_map(ruleset_spec_for_abi)
        .find_map(|(fs, net, sz)| {
            create_ruleset_with_spec(git_bin, repo, fs, net, sz).map(|fd| (fd, fs))
        })
}

/// Fails closed whenever any refused path or inode overlaps `top_fd`, `git_dir_fd`, or
/// `common_dir_fd` (since Landlock cannot carve nested denied subtrees out of an allowed dir).
pub(crate) fn check_repo_sandbox_isolation(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
) -> Option<()> {
    let top_real = fd_real_path(&repo.top_fd)?;
    let git_real = fd_real_path(&repo.git_dir_fd)?;
    let common_real = fd_real_path(&repo.common_dir_fd)?;
    let top_id = stat_id(&rustix::fs::fstat(&repo.top_fd).ok()?);
    let git_id = stat_id(&rustix::fs::fstat(&repo.git_dir_fd).ok()?);
    let common_id = stat_id(&rustix::fs::fstat(&repo.common_dir_fd).ok()?);
    for (real, id) in [
        (&top_real, top_id),
        (&git_real, git_id),
        (&common_real, common_id),
    ] {
        if !same_root_prefix(real, &repo.root, repo.case_insensitive)
            || blocked_entry(real, refused, repo.case_insensitive.then_some(true))
            || any_ancestor_refused_id(real, None, refused)
            || refused.iter().any(|r| {
                let icase = repo.case_insensitive || r.case_insensitive;
                r.dev_ino == Some(id)
                    || same_root_prefix(&r.path, real, icase)
                    || same_root_prefix(real, &r.path, icase)
            })
        {
            return None;
        }
    }
    Some(())
}

pub(crate) fn apply_landlock_child_fds(
    top_raw: libc::c_int,
    git_raw: libc::c_int,
    common_raw: libc::c_int,
    ruleset_raw: libc::c_int,
) -> std::io::Result<()> {
    // SAFETY: performs only async-signal-safe syscalls on integer descriptors passed to child.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        for fd in [top_raw, git_raw, common_raw] {
            syscall_ok(libc::fcntl(fd, libc::F_SETFD, 0 as libc::c_int) != -1)?;
        }
        syscall_ok(libc::fchdir(top_raw) != -1)?;
        syscall_ok(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0)?;
        let rc = libc::syscall(
            libc::SYS_landlock_restrict_self,
            ruleset_raw as libc::c_long,
            0 as libc::c_uint,
        );
        syscall_ok(rc == 0)?;
        let _ = libc::close(ruleset_raw);
    }
    Ok(())
}

fn attach_linux_pre_exec(
    cmd: &mut Command,
    top_raw: libc::c_int,
    git_raw: libc::c_int,
    common_raw: libc::c_int,
    ruleset_raw: libc::c_int,
) {
    // SAFETY: runs post-fork before exec; `apply_landlock_child_fds` runs async-signal-safe syscalls.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(move || apply_landlock_child_fds(top_raw, git_raw, common_raw, ruleset_raw));
    }
}

pub(crate) fn build_sandboxed_command(
    guard: LazyFetchGuard,
    read: GitRead,
    drivers: &BTreeSet<String>,
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
) -> Option<SandboxedGit> {
    check_repo_sandbox_isolation(repo, refused)?;
    let git_bin = resolve_git_binary()?;
    let (ruleset, _) = create_ruleset_for_abi(&git_bin, repo, landlock_abi())?;
    let top_raw = repo.top_fd.as_raw_fd();
    let git_raw = repo.git_dir_fd.as_raw_fd();
    let common_raw = repo.common_dir_fd.as_raw_fd();
    let mut cmd = Command::new(&git_bin);
    apply_git_isolation(&mut cmd, guard, read, drivers);
    cmd.env("GIT_WORK_TREE", format!("/proc/self/fd/{top_raw}"))
        .env("GIT_DIR", format!("/proc/self/fd/{git_raw}"))
        .env("GIT_COMMON_DIR", format!("/proc/self/fd/{common_raw}"));
    attach_linux_pre_exec(&mut cmd, top_raw, git_raw, common_raw, ruleset.as_raw_fd());
    Some(SandboxedGit {
        cmd,
        _guard: Some(ruleset),
    })
}
