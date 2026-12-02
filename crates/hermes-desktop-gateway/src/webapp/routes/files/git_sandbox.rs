use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hermes_core::git::{lazy_fetch_guard, GitRead, LazyFetchGuard};
use hermes_core::subprocess::CommandNoWindowExt;

pub(crate) const GIT_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// A prepared `git` command together with any kernel sandbox descriptor that must stay open until
/// `spawn()` completes.
pub(crate) struct SandboxedGit {
    pub(crate) cmd: Command,
    _guard: Option<OwnedFd>,
}

impl Deref for SandboxedGit {
    type Target = Command;

    fn deref(&self) -> &Self::Target {
        &self.cmd
    }
}

impl DerefMut for SandboxedGit {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cmd
    }
}

pub(crate) fn resolve_git_binary() -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let cand = dir.join("git");
        let Ok(meta) = std::fs::metadata(&cand) else {
            continue;
        };
        if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
            if let Ok(real) = std::fs::canonicalize(&cand) {
                return Some(real);
            }
        }
    }
    None
}

fn read_guards(read: GitRead) -> &'static [&'static str] {
    match read {
        GitRead::Status => &["--ignore-submodules=dirty"],
        GitRead::Diff | GitRead::Log => &[
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
        ],
        GitRead::RevParse | GitRead::LsFiles | GitRead::Branch | GitRead::Config => &[],
    }
}

fn apply_git_env(cmd: &mut Command, guard: LazyFetchGuard, drivers: &BTreeSet<String>) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "")
        .env("GIT_PAGER", "")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_EXTERNAL_DIFF", "")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_CEILING_DIRECTORIES")
        .env_remove("GIT_EXEC_PATH")
        .env_remove("GIT_TEMPLATE_DIR");
    if guard == LazyFetchGuard::NoPromisorRemote {
        cmd.env("GIT_NO_LAZY_FETCH", "1");
    }
    let mut idx = 0usize;
    for driver in drivers {
        for (setting, val) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            cmd.env(
                format!("GIT_CONFIG_KEY_{idx}"),
                format!("{driver}.{setting}"),
            )
            .env(format!("GIT_CONFIG_VALUE_{idx}"), val);
            idx += 1;
        }
    }
    cmd.env("GIT_CONFIG_COUNT", idx.to_string());
}

pub(crate) fn apply_git_isolation(
    cmd: &mut Command,
    guard: LazyFetchGuard,
    read: GitRead,
    drivers: &BTreeSet<String>,
) {
    apply_git_env(cmd, guard, drivers);
    cmd.arg("--no-optional-locks");
    if guard == LazyFetchGuard::Flag {
        cmd.arg("--no-lazy-fetch");
    }
    cmd.args([
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "diff.external=",
        "-c",
        "log.showSignature=false",
        "-c",
        "status.submoduleSummary=false",
        "-c",
        "diff.submodule=short",
        "-c",
        "submodule.recurse=false",
        "-c",
        "core.excludesFile=",
        "-c",
        "core.attributesFile=",
        "-c",
        "status.relativePaths=false",
        "-c",
        "diff.relative=false",
    ])
    .arg(read.name())
    .args(read_guards(read))
    .stdin(Stdio::null())
    .suppress_windows_console();
}

#[cfg(target_os = "linux")]
mod platform {
    use std::collections::BTreeSet;
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    use rustix::fs::{FileType, Mode, OFlags};

    use super::{apply_git_isolation, resolve_git_binary, SandboxedGit};
    use crate::webapp::routes::files::fs::stat_id;
    use crate::webapp::routes::files::git::PinnedRepo;
    use crate::webapp::routes::files::roots::RefusedEntry;
    use hermes_core::git::{GitRead, LazyFetchGuard};

    const LANDLOCK_RULE_PATH_BENEATH: libc::c_uint = 1;
    const ACCESS_READ_EXEC_DIR: u64 = (1 << 0) | (1 << 2) | (1 << 3);
    const ACCESS_READ_EXEC_FILE: u64 = (1 << 0) | (1 << 2);
    const ACCESS_READ_FILE: u64 = 1 << 2;
    const ACCESS_DEV_NULL: u64 = (1 << 1) | (1 << 2);
    const ACCESS_REPO_DIR: u64 = (1 << 2) | (1 << 3);
    const LANDLOCK_HANDLED_FS_V1: u64 = (1 << 13) - 1;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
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

    fn allow_system_path(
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

    fn allow_runtime_paths(ruleset: &OwnedFd, git_bin: &Path) -> Option<()> {
        for sys in [
            "/usr",
            "/lib",
            "/lib64",
            "/bin",
            "/sbin",
            "/etc/ld.so.cache",
            "/etc/ld.so.conf",
            "/etc/ld.so.conf.d",
        ] {
            allow_system_path(
                ruleset,
                Path::new(sys),
                ACCESS_READ_EXEC_DIR,
                ACCESS_READ_EXEC_FILE,
            )?;
        }
        allow_system_path(
            ruleset,
            git_bin,
            ACCESS_READ_EXEC_DIR,
            ACCESS_READ_EXEC_FILE,
        )?;
        if let Some(prefix) = git_bin.parent().and_then(Path::parent) {
            let core = prefix.join("libexec/git-core");
            if core.is_dir() {
                allow_system_path(ruleset, &core, ACCESS_READ_EXEC_DIR, ACCESS_READ_EXEC_FILE)?;
            }
        }
        allow_system_path(
            ruleset,
            Path::new("/dev/null"),
            ACCESS_DEV_NULL,
            ACCESS_DEV_NULL,
        )?;
        allow_system_path(
            ruleset,
            Path::new("/dev/urandom"),
            ACCESS_READ_FILE,
            ACCESS_READ_FILE,
        )
    }

    fn create_ruleset(git_bin: &Path, repo: &PinnedRepo) -> Option<OwnedFd> {
        let attr = LandlockRulesetAttr {
            handled_access_fs: LANDLOCK_HANDLED_FS_V1,
        };
        // SAFETY: `attr` is initialized and size matches Landlock ABI v1.
        let raw = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const LandlockRulesetAttr,
                std::mem::size_of::<LandlockRulesetAttr>(),
                0 as libc::c_uint,
            )
        };
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw` is a newly created descriptor from `landlock_create_ruleset`.
        let ruleset = unsafe { OwnedFd::from_raw_fd(raw as libc::c_int) };
        allow_runtime_paths(&ruleset, git_bin)?;
        add_landlock_fd(&ruleset, &repo.top_fd, ACCESS_REPO_DIR)?;
        add_landlock_fd(&ruleset, &repo.git_dir_fd, ACCESS_REPO_DIR)?;
        let git_st = rustix::fs::fstat(&repo.git_dir_fd).ok()?;
        let common_st = rustix::fs::fstat(&repo.common_dir_fd).ok()?;
        if stat_id(&git_st) != stat_id(&common_st) {
            add_landlock_fd(&ruleset, &repo.common_dir_fd, ACCESS_REPO_DIR)?;
        }
        Some(ruleset)
    }

    fn attach_linux_pre_exec(
        cmd: &mut Command,
        top_raw: libc::c_int,
        git_raw: libc::c_int,
        common_raw: libc::c_int,
        ruleset_raw: libc::c_int,
    ) {
        // SAFETY: runs post-fork before exec; performs only async-signal-safe syscalls.
        unsafe {
            cmd.pre_exec(move || {
                for fd in [top_raw, git_raw, common_raw] {
                    if libc::fcntl(fd, libc::F_SETFD, 0 as libc::c_int) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::fchdir(top_raw) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::prctl(
                    libc::PR_SET_NO_NEW_PRIVS,
                    1 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::syscall(
                    libc::SYS_landlock_restrict_self,
                    ruleset_raw as libc::c_long,
                    0 as libc::c_uint,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                let _ = libc::close(ruleset_raw);
                Ok(())
            });
        }
    }

    pub(crate) fn build_sandboxed_command(
        guard: LazyFetchGuard,
        read: GitRead,
        drivers: &BTreeSet<String>,
        repo: &PinnedRepo,
        _refused: &[RefusedEntry],
    ) -> Option<SandboxedGit> {
        let git_bin = resolve_git_binary()?;
        let ruleset = create_ruleset(&git_bin, repo)?;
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
}

#[cfg(target_vendor = "apple")]
mod platform {
    use std::collections::BTreeSet;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    use rustix::fs::AtFlags;

    use super::{apply_git_isolation, resolve_git_binary, SandboxedGit};
    use crate::webapp::routes::files::fs::{fd_real_path, open_dir_walk_under, stat_id};
    use crate::webapp::routes::files::git::PinnedRepo;
    use crate::webapp::routes::files::roots::{blocked_entry, same_root_prefix, RefusedEntry};
    use hermes_core::git::{GitRead, LazyFetchGuard};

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
            profile.push_str(&format!("(deny file-read* (subpath {q}))\n"));
        }
        Some(())
    }

    const SEATBELT_PROLOGUE: &str = "(version 1)\n(deny default)\n(allow process-exec process-fork)\n(allow sysctl-read)\n(allow mach-lookup)\n(allow file-read-metadata)\n";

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
            "{SEATBELT_PROLOGUE}(allow file-map-executable (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications/Xcode.app\") (subpath {git_bin_dir}))\n(allow file-read* (subpath \"/usr\") (subpath \"/bin\") (subpath \"/sbin\") (subpath \"/System\") (subpath \"/Library\") (subpath \"/opt/homebrew\") (subpath \"/usr/local\") (subpath \"/Applications/Xcode.app\") (subpath \"/private/var/db\") (literal \"/dev/null\") (literal \"/dev/urandom\") (subpath {git_bin_dir}) (subpath {top_q}) (subpath {git_q}) (subpath {common_q}))\n(allow file-write* (literal \"/dev/null\"))\n"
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
    ) -> Option<(
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        bool,
    )> {
        let top_real = fd_real_path(&repo.top_fd)?;
        let git_real = fd_real_path(&repo.git_dir_fd)?;
        let common_real = fd_real_path(&repo.common_dir_fd)?;
        for p in [&top_real, &git_real, &common_real] {
            if !same_root_prefix(p, &repo.root, repo.case_insensitive)
                || blocked_entry(p, refused, None)
            {
                return None;
            }
        }
        let git_st = rustix::fs::fstat(&repo.git_dir_fd).ok()?;
        let common_st = rustix::fs::fstat(&repo.common_dir_fd).ok()?;
        let dot_git_ok = rustix::fs::statat(&repo.top_fd, ".git", AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|s| stat_id(&s) == stat_id(&git_st));
        let in_place_standard = dot_git_ok
            && stat_id(&git_st) == stat_id(&common_st)
            && git_real == top_real.join(".git");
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
        let (top_real, git_real, common_real, in_place_standard) =
            verify_macos_dirs(repo, refused)?;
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
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
mod platform {
    use std::collections::BTreeSet;

    use super::SandboxedGit;
    use crate::webapp::routes::files::git::PinnedRepo;
    use crate::webapp::routes::files::roots::RefusedEntry;
    use hermes_core::git::{GitRead, LazyFetchGuard};

    pub(crate) fn build_sandboxed_command(
        _guard: LazyFetchGuard,
        _read: GitRead,
        _drivers: &BTreeSet<String>,
        _repo: &PinnedRepo,
        _refused: &[RefusedEntry],
    ) -> Option<SandboxedGit> {
        None
    }
}

pub(crate) use platform::build_sandboxed_command;

pub(crate) fn lazy_fetch_mode() -> Option<LazyFetchGuard> {
    lazy_fetch_guard()
}

fn wait_within_deadline(
    mut child: std::process::Child,
    deadline: Instant,
) -> Option<std::process::ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Runs `cmd` with a hard `timeout` and a `GIT_OUTPUT_MAX_BYTES` stdout cap, returning `None` if
/// spawning fails, the deadline expires, or stdout exceeds the cap.
pub(crate) fn run_git_capped<S: AsRef<OsStr>>(
    mut cmd: SandboxedGit,
    args: &[S],
    timeout: Duration,
) -> Option<(bool, Vec<u8>)> {
    if timeout.is_zero() {
        return None;
    }
    cmd.args(args);
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(GIT_OUTPUT_MAX_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = tx.send(res);
    });
    let deadline = Instant::now() + timeout;
    let status = wait_within_deadline(child, deadline)?;
    let stdout = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?
        .ok()?;
    if stdout.len() > GIT_OUTPUT_MAX_BYTES {
        return None;
    }
    Some((status.success(), stdout))
}
