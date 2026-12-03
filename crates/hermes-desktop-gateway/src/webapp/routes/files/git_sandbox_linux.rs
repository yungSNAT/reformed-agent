use std::collections::BTreeSet;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, CWD};

use super::fs::{fd_real_path, open_dir_walk, stat_id};
use super::git::PinnedRepo;
use super::git_mount::{mount_overlaps_refused, read_self_mountinfo, MountInfo};
use super::git_sandbox::{apply_git_isolation, resolve_git_binary, syscall_ok, SandboxedGit};
use super::git_walk::dir_clean_of_refused_files;
use super::roots::{any_ancestor_refused_id, same_root_prefix, DevIno, RefusedEntry};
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

fn runtime_path_overlaps_refused(
    path: &Path,
    real: &Path,
    id: DevIno,
    is_dir: bool,
    refused: &[RefusedEntry],
) -> bool {
    if any_ancestor_refused_id(real, None, refused) {
        return true;
    }
    refused.iter().any(|r| {
        r.dev_ino == Some(id)
            || same_root_prefix(real, &r.path, r.case_insensitive)
            || same_root_prefix(path, &r.path, r.case_insensitive)
            || (is_dir
                && (same_root_prefix(&r.path, real, r.case_insensitive)
                    || same_root_prefix(&r.path, path, r.case_insensitive)))
    })
}

pub(crate) fn hardlinked_refused_file_ids(refused: &[RefusedEntry]) -> Vec<DevIno> {
    refused
        .iter()
        .filter(|r| r.is_file)
        .filter_map(
            |r| match rustix::fs::statat(CWD, &r.path, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) if st.st_nlink > 1 => Some(r.dev_ino.unwrap_or_else(|| stat_id(&st))),
                Ok(_) => None,
                Err(_) => r.dev_ino,
            },
        )
        .collect()
}

fn dir_shares_device(
    real: &Path,
    dir_dev: i128,
    hardlinks: &[DevIno],
    mountinfo: Option<&[MountInfo]>,
) -> bool {
    hardlinks.iter().any(|(d, _)| *d == dir_dev)
        || mountinfo.is_some_and(|mounts| {
            mounts.iter().any(|m| {
                same_root_prefix(&m.mount_point, real, false)
                    && hardlinks.iter().any(|(d, _)| *d == i128::from(m.dev))
            })
        })
}

fn runtime_dir_clean(
    real: &Path,
    dir_dev: i128,
    refused: &[RefusedEntry],
    mountinfo: Option<&[MountInfo]>,
) -> bool {
    let hardlinks = hardlinked_refused_file_ids(refused);
    if hardlinks.is_empty() || !dir_shares_device(real, dir_dev, &hardlinks, mountinfo) {
        return true;
    }
    let Ok(dir_fd) = open_dir_walk(real) else {
        return false;
    };
    dir_clean_of_refused_files(&dir_fd, &hardlinks, Instant::now() + Duration::from_secs(2))
}

pub(crate) fn allow_system_path_with(
    ruleset: &OwnedFd,
    path: &Path,
    dir_acc: u64,
    file_acc: u64,
    refused: &[RefusedEntry],
    mountinfo: Option<&[MountInfo]>,
) -> Option<()> {
    let fd = match rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => return Some(()),
        Err(_) => return None,
    };
    let st = rustix::fs::fstat(&fd).ok()?;
    let is_dir = FileType::from_raw_mode(st.st_mode) == FileType::Directory;
    let real = fd_real_path(&fd)?;
    if runtime_path_overlaps_refused(path, &real, stat_id(&st), is_dir, refused)
        || mount_overlaps_refused(&real, is_dir, refused, mountinfo)
        || (is_dir && !runtime_dir_clean(&real, i128::from(st.st_dev), refused, mountinfo))
    {
        return None;
    }
    let access = if is_dir { dir_acc } else { file_acc };
    add_landlock_fd(ruleset, &fd, access)
}

#[cfg(test)]
pub(crate) fn allow_system_path(
    ruleset: &OwnedFd,
    path: &Path,
    dir_acc: u64,
    file_acc: u64,
    refused: &[RefusedEntry],
) -> Option<()> {
    let mounts = (!refused.is_empty()).then(read_self_mountinfo).flatten();
    allow_system_path_with(ruleset, path, dir_acc, file_acc, refused, mounts.as_deref())
}

/// Where a `DT_NEEDED` name without a slash is looked up, in order.
const LIB_DIRS: [&str; 8] = [
    "/lib/x86_64-linux-gnu",
    "/usr/lib/x86_64-linux-gnu",
    "/lib/aarch64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/lib64",
    "/usr/lib64",
    "/lib",
    "/usr/lib",
];
const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const PT_INTERP: u64 = 3;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;

fn le(img: &[u8], at: usize, n: usize) -> Option<u64> {
    let bytes = img.get(at..at.checked_add(n)?)?;
    Some(
        bytes
            .iter()
            .rev()
            .fold(0, |acc, &b| (acc << 8) | u64::from(b)),
    )
}

/// The loader (`PT_INTERP`) and `DT_NEEDED` names of a little-endian ELF64 image.
pub(crate) fn elf_deps(img: &[u8]) -> Option<(Option<String>, Vec<String>)> {
    if !img.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let phoff = usize::try_from(le(img, 0x20, 8)?).ok()?;
    let phdrs = (0..le(img, 0x38, 2)? as usize)
        .map(|i| {
            let p = phoff.checked_add(i * 56)?;
            // p_type, p_offset, p_vaddr, p_filesz
            Some([
                le(img, p, 4)?,
                le(img, p + 8, 8)?,
                le(img, p + 16, 8)?,
                le(img, p + 32, 8)?,
            ])
        })
        .collect::<Option<Vec<_>>>()?;
    let cstr = |off: u64| {
        let s = img.get(usize::try_from(off).ok()?..)?;
        let end = s.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&s[..end]).into_owned())
    };
    let interp = phdrs
        .iter()
        .find(|p| p[0] == PT_INTERP)
        .and_then(|p| cstr(p[1]));
    let Some(dynamic) = phdrs.iter().find(|p| p[0] == PT_DYNAMIC) else {
        return Some((interp, Vec::new()));
    };
    let entries: Vec<(u64, u64)> = (0..dynamic[3] / 16)
        .map_while(|i| {
            let at = usize::try_from(dynamic[1].checked_add(i * 16)?).ok()?;
            Some((le(img, at, 8)?, le(img, at + 8, 8)?))
        })
        .take_while(|&(tag, _)| tag != 0)
        .collect();
    let strtab = entries.iter().find(|e| e.0 == DT_STRTAB)?.1;
    let load = phdrs
        .iter()
        .find(|p| p[0] == PT_LOAD && p[2] <= strtab && strtab - p[2] < p[3])?;
    let base = (strtab - load[2]).checked_add(load[1])?;
    let needed = entries
        .iter()
        .filter(|e| e.0 == DT_NEEDED)
        .filter_map(|e| cstr(base.checked_add(e.1)?))
        .collect();
    Some((interp, needed))
}

/// The loader cache, the loader and every shared object `git_bin` loads: the sandbox grants
/// these files, never a library tree.
pub(crate) fn runtime_files(git_bin: &Path) -> Vec<PathBuf> {
    let mut files = vec![PathBuf::from("/etc/ld.so.cache")];
    let mut queue = vec![git_bin.to_path_buf()];
    while let Some(obj) = queue.pop() {
        let Some((interp, needed)) = std::fs::read(&obj).ok().as_deref().and_then(elf_deps) else {
            continue;
        };
        // `join` keeps an absolute name as it is.
        let libs = needed.into_iter().filter_map(|name| {
            LIB_DIRS
                .iter()
                .map(|dir| Path::new(dir).join(&name))
                .find(|p| p.is_file())
        });
        for dep in interp.map(PathBuf::from).into_iter().chain(libs) {
            if !files.contains(&dep) {
                files.push(dep.clone());
                queue.push(dep);
            }
        }
    }
    files
}

fn allow_git_bin_paths(
    ruleset: &OwnedFd,
    git_bin: &Path,
    fs_mask: u64,
    refused: &[RefusedEntry],
    mounts: Option<&[MountInfo]>,
) -> Option<()> {
    let dir_acc = ACCESS_READ_EXEC_DIR & fs_mask;
    let file_acc = ACCESS_READ_EXEC_FILE & fs_mask;
    allow_system_path_with(ruleset, git_bin, dir_acc, file_acc, refused, mounts)?;
    for rel in ["libexec/git-core", "lib/git-core"] {
        if let Some(core) = git_bin
            .parent()
            .and_then(Path::parent)
            .map(|prefix| prefix.join(rel))
            .filter(|dir| dir.is_dir())
        {
            allow_system_path_with(ruleset, &core, dir_acc, file_acc, refused, mounts)?;
        }
    }
    Some(())
}

pub(crate) fn allow_runtime_paths_masked(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[PathBuf],
    dev_null: &Path,
    dev_urandom: &Path,
    fs_mask: u64,
    refused: &[RefusedEntry],
) -> Option<()> {
    let mounts = (!refused.is_empty()).then(read_self_mountinfo).flatten();
    let dir_acc = ACCESS_READ_EXEC_DIR & fs_mask;
    let file_acc = ACCESS_READ_EXEC_FILE & fs_mask;
    for sys in sys_paths {
        allow_system_path_with(ruleset, sys, dir_acc, file_acc, refused, mounts.as_deref())?;
    }
    allow_git_bin_paths(ruleset, git_bin, fs_mask, refused, mounts.as_deref())?;
    for (dev, access) in [
        (dev_null, ACCESS_DEV_NULL & fs_mask),
        (dev_urandom, ACCESS_READ_FILE & fs_mask),
    ] {
        allow_system_path_with(ruleset, dev, access, access, refused, mounts.as_deref())?;
    }
    Some(())
}

#[cfg(test)]
pub(crate) fn allow_runtime_paths_with(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[PathBuf],
    dev_null: &Path,
    dev_urandom: &Path,
    refused: &[RefusedEntry],
) -> Option<()> {
    allow_runtime_paths_masked(
        ruleset,
        git_bin,
        sys_paths,
        dev_null,
        dev_urandom,
        LANDLOCK_HANDLED_FS_V1,
        refused,
    )
}

fn allow_runtime_paths(
    ruleset: &OwnedFd,
    git_bin: &Path,
    fs_mask: u64,
    refused: &[RefusedEntry],
) -> Option<()> {
    allow_runtime_paths_masked(
        ruleset,
        git_bin,
        &runtime_files(git_bin),
        Path::new("/dev/null"),
        Path::new("/dev/urandom"),
        fs_mask,
        refused,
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
    refused: &[RefusedEntry],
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
    allow_runtime_paths(&ruleset, git_bin, handled_access_fs, refused)?;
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
        &[],
    )
}

pub(crate) fn create_ruleset_for_abi(
    git_bin: &Path,
    repo: &PinnedRepo,
    max_abi: i64,
    refused: &[RefusedEntry],
) -> Option<(OwnedFd, u64)> {
    [4, 3, 2, 1]
        .into_iter()
        .filter(|&v| v <= max_abi)
        .filter_map(ruleset_spec_for_abi)
        .find_map(|(fs, net, sz)| {
            create_ruleset_with_spec(git_bin, repo, fs, net, sz, refused).map(|fd| (fd, fs))
        })
}

pub(crate) fn check_repo_sandbox_isolation_with(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
    mountinfo: Option<&[MountInfo]>,
) -> Option<()> {
    let dirs = repo.verified_dirs(refused)?;
    for (real, id) in [
        (&dirs.top_real, dirs.top_id),
        (&dirs.git_real, dirs.git_id),
        (&dirs.common_real, dirs.common_id),
    ] {
        if refused.iter().any(|r| {
            let icase = repo.case_insensitive || r.case_insensitive;
            r.dev_ino == Some(id)
                || same_root_prefix(&r.path, real, icase)
                || same_root_prefix(real, &r.path, icase)
        }) || mount_overlaps_refused(real, true, refused, mountinfo)
        {
            return None;
        }
    }
    Some(())
}

/// Fails closed whenever any refused path, inode, or mount alias overlaps `top_fd`,
/// `git_dir_fd`, or `common_dir_fd` (since Landlock cannot carve nested denied subtrees out).
pub(crate) fn check_repo_sandbox_isolation(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
) -> Option<()> {
    let mounts = (!refused.is_empty()).then(read_self_mountinfo).flatten();
    check_repo_sandbox_isolation_with(repo, refused, mounts.as_deref())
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
    let (ruleset, _) = create_ruleset_for_abi(&git_bin, repo, landlock_abi(), refused)?;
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
