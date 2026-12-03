use std::collections::BTreeSet;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, CWD};

use super::fs::{fd_real_path, stat_id};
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
pub(crate) const ACCESS_READ_EXEC_FILE: u64 = (1 << 0) | (1 << 2);
pub(crate) const ACCESS_READ_FILE: u64 = 1 << 2;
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

/// Device numbers cannot show that a hard link is out of the tree (overlayfs reports a
/// directory's and a file's devices differently), so the pinned tree is walked whenever a
/// refused file reports more than 1 link. A filesystem that reports 1 for a linked file (some
/// FUSE ones) is not walked.
fn runtime_dir_clean(dir_fd: &OwnedFd, refused: &[RefusedEntry]) -> bool {
    let hardlinks = hardlinked_refused_file_ids(refused);
    dir_clean_of_refused_files(dir_fd, &hardlinks, Instant::now() + Duration::from_secs(2))
}

pub(crate) fn allow_system_path_with(
    ruleset: &OwnedFd,
    path: &Path,
    want: FileType,
    access: u64,
    refused: &[RefusedEntry],
    mountinfo: Option<&[MountInfo]>,
) -> Option<()> {
    let fd = match rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => return Some(()),
        Err(_) => return None,
    };
    let st = rustix::fs::fstat(&fd).ok()?;
    let file_type = FileType::from_raw_mode(st.st_mode);
    let is_dir = file_type == FileType::Directory;
    let real = fd_real_path(&fd)?;
    // Only the expected type is granted: anything swapped in after a caller's check is refused.
    if file_type != want
        || runtime_path_overlaps_refused(path, &real, stat_id(&st), is_dir, refused)
        || mount_overlaps_refused(&real, is_dir, refused, mountinfo)
        || (is_dir && !runtime_dir_clean(&fd, refused))
    {
        return None;
    }
    add_landlock_fd(ruleset, &fd, access)
}

#[cfg(test)]
pub(crate) fn allow_system_path(
    ruleset: &OwnedFd,
    path: &Path,
    want: FileType,
    access: u64,
    refused: &[RefusedEntry],
) -> Option<()> {
    let mounts = (!refused.is_empty()).then(read_self_mountinfo).flatten();
    allow_system_path_with(ruleset, path, want, access, refused, mounts.as_deref())
}

/// The Debian multiarch tuple for a Rust `std::env::consts::ARCH` value.
pub(crate) fn multiarch(arch: &str, little_endian: bool) -> String {
    match (arch, little_endian) {
        ("powerpc64", true) => "powerpc64le-linux-gnu".into(),
        _ => format!("{arch}-linux-gnu"),
    }
}

/// Where an object's `DT_NEEDED` names are looked up, in order: its absolute search entries
/// (`$ORIGIN` ones are skipped), then the default library directories. Only the object's own
/// entries are used, though the loader also searches the `DT_RPATH` of the objects that loaded
/// it: a library found only there is not granted, so git fails to start.
fn lib_dirs(search: &[String]) -> Vec<PathBuf> {
    let tuple = multiarch(std::env::consts::ARCH, cfg!(target_endian = "little"));
    let defaults = [
        format!("/lib/{tuple}"),
        format!("/usr/lib/{tuple}"),
        "/lib64".into(),
        "/usr/lib64".into(),
        "/lib".into(),
        "/usr/lib".into(),
        "/usr/local/lib".into(),
    ];
    search
        .iter()
        .flat_map(|s| s.split(':'))
        .filter(|dir| dir.starts_with('/') && !dir.contains('$'))
        .map(String::from)
        .chain(defaults)
        .map(PathBuf::from)
        .collect()
}
const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const PT_INTERP: u64 = 3;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;

fn le(img: &[u8], at: usize, n: usize) -> Option<u64> {
    let bytes = img.get(at..at.checked_add(n)?)?;
    Some(
        bytes
            .iter()
            .rev()
            .fold(0, |acc, &b| (acc << 8) | u64::from(b)),
    )
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ElfDeps {
    /// The loader (`PT_INTERP`).
    pub(crate) interp: Option<String>,
    pub(crate) needed: Vec<String>,
    /// The raw `DT_RUNPATH` strings, or the `DT_RPATH` ones when there is no `DT_RUNPATH`, as
    /// the loader ignores `DT_RPATH` then.
    pub(crate) search: Vec<String>,
}

/// The loader and dynamic dependencies of a little-endian ELF64 image.
pub(crate) fn elf_deps(img: &[u8]) -> Option<ElfDeps> {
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
        return Some(ElfDeps {
            interp,
            ..ElfDeps::default()
        });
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
    let strings = |tag: u64| -> Vec<String> {
        entries
            .iter()
            .filter(|e| e.0 == tag)
            .filter_map(|e| cstr(base.checked_add(e.1)?))
            .collect()
    };
    let runpath = strings(DT_RUNPATH);
    let search = if runpath.is_empty() {
        strings(DT_RPATH)
    } else {
        runpath
    };
    Some(ElfDeps {
        interp,
        needed: strings(DT_NEEDED),
        search,
    })
}

/// musl reads its search path from `/etc/ld-musl-<arch>.path`, named after its loader.
pub(crate) fn musl_path_file(interp: &str) -> Option<PathBuf> {
    let name = Path::new(interp).file_name()?.to_str()?;
    let arch = name.strip_prefix("ld-musl-")?.strip_suffix(".so.1")?;
    Some(PathBuf::from(format!("/etc/ld-musl-{arch}.path")))
}

/// Each file `git_bin` needs to start, with its access: `/etc/ld.so.cache` and musl's
/// `/etc/ld-musl-<arch>.path` are read, the loader and every shared object `git_bin` loads are
/// read and executed. The sandbox grants these files, never a library tree.
pub(crate) fn runtime_files(git_bin: &Path) -> Vec<(PathBuf, u64)> {
    let mut files = vec![(PathBuf::from("/etc/ld.so.cache"), ACCESS_READ_FILE)];
    let mut queue = vec![git_bin.to_path_buf()];
    while let Some(obj) = queue.pop() {
        let Some(deps) = std::fs::read(&obj).ok().as_deref().and_then(elf_deps) else {
            static UNREADABLE: Once = Once::new();
            if obj == git_bin {
                UNREADABLE.call_once(|| {
                    let why = format!(
                        "{} is unreadable or not a 64-bit little-endian ELF, so no library is granted",
                        git_bin.display()
                    );
                    tracing::warn!("{why}");
                });
            }
            continue;
        };
        let dirs = lib_dirs(&deps.search);
        // A name with a slash is a path the loader opens as it is: never granted.
        let libs = deps
            .needed
            .into_iter()
            .filter(|name| !name.contains('/'))
            .filter_map(|name| {
                let lib = dirs.iter().map(|dir| dir.join(&name)).find(|p| p.is_file());
                static MISSING: Once = Once::new();
                if lib.is_none() {
                    MISSING.call_once(|| {
                        let why = format!(
                            "{name}, needed by {}, was not found: the sandboxed git may not start",
                            obj.display()
                        );
                        tracing::warn!("{why}");
                    });
                }
                lib
            });
        let musl = deps
            .interp
            .as_deref()
            .and_then(musl_path_file)
            .filter(|p| p.is_file())
            .map(|p| (p, ACCESS_READ_FILE));
        let interp = deps
            .interp
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file());
        let objects = interp.into_iter().chain(libs);
        for dep in musl
            .into_iter()
            .chain(objects.map(|p| (p, ACCESS_READ_EXEC_FILE)))
        {
            if !files.contains(&dep) {
                queue.push(dep.0.clone());
                files.push(dep);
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
    allow_system_path_with(
        ruleset,
        git_bin,
        FileType::RegularFile,
        file_acc,
        refused,
        mounts,
    )?;
    for rel in ["libexec/git-core", "lib/git-core"] {
        if let Some(core) = git_bin
            .parent()
            .and_then(Path::parent)
            .map(|prefix| prefix.join(rel))
            .filter(|dir| dir.is_dir())
        {
            allow_system_path_with(
                ruleset,
                &core,
                FileType::Directory,
                dir_acc,
                refused,
                mounts,
            )?;
        }
    }
    Some(())
}

pub(crate) fn allow_runtime_paths_masked(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[(PathBuf, u64)],
    dev_null: &Path,
    dev_urandom: &Path,
    fs_mask: u64,
    refused: &[RefusedEntry],
) -> Option<()> {
    let mounts = (!refused.is_empty()).then(read_self_mountinfo).flatten();
    for (sys, access) in sys_paths {
        allow_system_path_with(
            ruleset,
            sys,
            FileType::RegularFile,
            access & fs_mask,
            refused,
            mounts.as_deref(),
        )?;
    }
    allow_git_bin_paths(ruleset, git_bin, fs_mask, refused, mounts.as_deref())?;
    for (dev, access) in [
        (dev_null, ACCESS_DEV_NULL & fs_mask),
        (dev_urandom, ACCESS_READ_FILE & fs_mask),
    ] {
        allow_system_path_with(
            ruleset,
            dev,
            FileType::CharacterDevice,
            access,
            refused,
            mounts.as_deref(),
        )?;
    }
    Some(())
}

#[cfg(test)]
pub(crate) fn allow_runtime_paths_with(
    ruleset: &OwnedFd,
    git_bin: &Path,
    sys_paths: &[(PathBuf, u64)],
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

fn new_ruleset(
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
    Some(unsafe { OwnedFd::from_raw_fd(raw as libc::c_int) })
}

fn fill_ruleset(
    ruleset: OwnedFd,
    git_bin: &Path,
    repo: &PinnedRepo,
    handled_access_fs: u64,
    refused: &[RefusedEntry],
) -> Option<OwnedFd> {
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
    let ruleset = new_ruleset(handled_access_fs, 0, std::mem::size_of::<u64>())?;
    fill_ruleset(ruleset, git_bin, repo, handled_access_fs, &[])
}

/// Falls back to a lower ABI only when the kernel cannot create the ruleset: any later refusal
/// refuses, so a ruleset never silently loses its network rules.
pub(crate) fn create_ruleset_for_abi(
    git_bin: &Path,
    repo: &PinnedRepo,
    max_abi: i64,
    refused: &[RefusedEntry],
) -> Option<(OwnedFd, u64)> {
    let (ruleset, fs) = [4, 3, 2, 1]
        .into_iter()
        .filter(|&v| v <= max_abi)
        .filter_map(ruleset_spec_for_abi)
        .find_map(|(fs, net, sz)| Some((new_ruleset(fs, net, sz)?, fs)))?;
    fill_ruleset(ruleset, git_bin, repo, fs, refused).map(|fd| (fd, fs))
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
