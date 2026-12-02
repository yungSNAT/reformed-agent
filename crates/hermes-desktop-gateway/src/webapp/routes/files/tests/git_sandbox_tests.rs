use std::collections::BTreeSet;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use hermes_core::git::{GitRead, LazyFetchGuard};

use super::super::git::{
    open_repo, repo_dir, untracked_lines_pinned, untracked_lines_with, walk_entries,
};
use super::super::git_parse::{
    filter_status_entries, git_pathspecs_with, numstat_counts_bytes, parse_branch_headers,
};
use super::super::git_sandbox::{
    apply_git_isolation, resolve_git_binary_in, run_git_capped, SandboxedGit,
};
#[cfg(target_os = "linux")]
use super::super::git_sandbox_linux::{
    allow_runtime_paths_with, allow_system_path, apply_landlock_child_fds,
    create_ruleset_with_access, syscall_ok, LANDLOCK_HANDLED_FS_V1,
};
use super::super::roots::RefusedEntry;
use super::{at, commit_all, roots, run, tree};

#[test]
fn resolve_git_binary_and_apply_git_isolation_edges() {
    let t = tree();
    let dir_named_git = t.root.join("dir_bin");
    std::fs::create_dir_all(dir_named_git.join("git")).unwrap();
    let bin_dir = t.root.join("fake_bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let fake_git = bin_dir.join("git");
    std::fs::write(&fake_git, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(resolve_git_binary_in(OsStr::new("")), None);
    assert_eq!(
        resolve_git_binary_in(&std::env::join_paths([&dir_named_git, &bin_dir]).unwrap()),
        None
    );
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(resolve_git_binary_in(bin_dir.as_os_str()), Some(fake_git));

    // Exercise both LazyFetchGuard variants and all read_guards arms.
    let drivers = BTreeSet::from(["filter.evil".to_owned()]);
    for (guard, read) in [
        (LazyFetchGuard::Flag, GitRead::Status),
        (LazyFetchGuard::NoPromisorRemote, GitRead::Diff),
        (LazyFetchGuard::NoPromisorRemote, GitRead::RevParse),
    ] {
        let mut cmd = Command::new("true");
        apply_git_isolation(&mut cmd, guard, read, &drivers);
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "GIT_CONFIG_COUNT" && v == Some(OsStr::new("4"))));
        if guard == LazyFetchGuard::Flag {
            assert!(cmd.get_args().any(|a| a == "--no-lazy-fetch"));
        } else {
            assert!(cmd
                .get_envs()
                .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v == Some(OsStr::new("1"))));
        }
    }
}

#[test]
fn run_git_capped_handles_timeout_oversize_and_exit_status() {
    let t = tree();
    let wrap = |bin: &OsStr| {
        let mut s = SandboxedGit {
            cmd: Command::new(bin),
            _guard: None,
        };
        let _ = s.get_program();
        s.stdin(std::process::Stdio::null());
        s
    };
    assert_eq!(
        run_git_capped(wrap(OsStr::new("false")), &[] as &[&str], Duration::ZERO),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap(OsStr::new("false")),
            &[] as &[&str],
            Duration::from_secs(2)
        ),
        Some((false, Vec::new()))
    );
    assert_eq!(
        run_git_capped(
            wrap(t.root.join("missing-bin-xyz").as_os_str()),
            &[] as &[&str],
            Duration::from_secs(1)
        ),
        None
    );
    assert_eq!(
        run_git_capped(wrap(OsStr::new("sleep")), &["5"], Duration::from_millis(40)),
        None
    );
    assert_eq!(
        run_git_capped(
            wrap(OsStr::new("dd")),
            &["if=/dev/zero", "bs=65536", "count=65"],
            Duration::from_secs(5),
        ),
        None
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_landlock_ruleset_handles_invalid_access_libexec_and_worktrees() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let wt = t.root.join("wt");
    run(
        &repo,
        &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
    );
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "wt"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();

    // `handled_access_fs = 0` triggers landlock_create_ruleset(-EINVAL) cleanly.
    assert!(create_ruleset_with_access(std::path::Path::new("/usr/bin/git"), &pinned, 0).is_none());

    let fake_prefix = t.root.join("git_prefix");
    let fake_bin = fake_prefix.join("bin/git");
    std::fs::create_dir_all(fake_prefix.join("bin")).unwrap();
    std::fs::create_dir_all(fake_prefix.join("libexec/git-core")).unwrap();
    std::fs::write(&fake_bin, "#!/bin/sh\n").unwrap();
    let ruleset = create_ruleset_with_access(&fake_bin, &pinned, LANDLOCK_HANDLED_FS_V1)
        .expect("landlock v1 available or kernel skipped");
    assert!(allow_system_path(&ruleset, &t.root.join("missing"), 1, 1).is_some());
    assert!(allow_system_path(&ruleset, &fake_bin.join("child"), 1, 1).is_some());
    assert!(allow_system_path(&ruleset, Path::new("bad\0path"), 1, 1).is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_allow_runtime_paths_and_syscall_ok_cover_errors() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    let fake_bin = t.root.join("git");
    std::fs::write(&fake_bin, "#!/bin/sh\n").unwrap();
    let ruleset = create_ruleset_with_access(&fake_bin, &pinned, LANDLOCK_HANDLED_FS_V1)
        .expect("landlock v1");
    let dev_null_fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
    assert!(allow_runtime_paths_with(
        &dev_null_fd,
        &fake_bin,
        &["/usr"],
        Path::new("/dev/null"),
        Path::new("/dev/urandom"),
    )
    .is_none());
    assert!(allow_runtime_paths_with(
        &ruleset,
        Path::new("bad\0git"),
        &[],
        Path::new("/dev/null"),
        Path::new("/dev/urandom"),
    )
    .is_none());
    assert!(allow_runtime_paths_with(
        &ruleset,
        &fake_bin,
        &[],
        Path::new("bad\0null"),
        Path::new("/dev/urandom"),
    )
    .is_none());
    assert!(syscall_ok(true).is_ok());
    assert!(syscall_ok(false).is_err());
    assert!(apply_landlock_child_fds(-1, -1, -1, -1).is_err());
    assert!(apply_landlock_child_fds(dev_null_fd.as_raw_fd(), -1, -1, -1).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_landlock_child_subprocess_exercises_apply_landlock_child_fds() {
    if std::env::var_os("HERMES_TEST_LANDLOCK_CHILD").is_none() {
        let exe = std::env::current_exe().unwrap();
        let status = Command::new(exe)
            .env("HERMES_TEST_LANDLOCK_CHILD", "1")
            .args([
                "--exact",
                "webapp::routes::files::tests::git_sandbox_tests::linux_landlock_child_subprocess_exercises_apply_landlock_child_fds",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "landlock child test failed: {status}");
        return;
    }
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    let ruleset =
        create_ruleset_with_access(Path::new("/usr/bin/git"), &pinned, LANDLOCK_HANDLED_FS_V1)
            .expect("landlock v1");
    if let Some(prof_dir) = std::env::var_os("LLVM_PROFILE_FILE")
        .as_deref()
        .and_then(|p| Path::new(p).parent().filter(|d| d.is_dir()))
    {
        let _ = allow_system_path(
            &ruleset,
            prof_dir,
            LANDLOCK_HANDLED_FS_V1,
            LANDLOCK_HANDLED_FS_V1,
        );
    }
    let (top, git, common) = (
        pinned.top_fd.as_raw_fd(),
        pinned.git_dir_fd.as_raw_fd(),
        pinned.common_dir_fd.as_raw_fd(),
    );
    assert!(apply_landlock_child_fds(top, git, common, -1).is_err());
    assert!(apply_landlock_child_fds(top, git, common, ruleset.into_raw_fd()).is_ok());
}

#[test]
fn untracked_lines_pinned_and_with_cover_root_mismatch_and_missing_dir() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let mut pinned = open_repo(&dir, &r.refused).unwrap();

    for bad in ["../outside/secret.txt", "/etc/passwd", ".env"] {
        assert_eq!(untracked_lines_pinned(&pinned, bad, &r.refused), 0, "{bad}");
    }
    pinned.root = repo.join("src");
    assert_eq!(untracked_lines_pinned(&pinned, "missing.txt", &[]), 0);
    assert_eq!(
        untracked_lines_with(
            &t.outside,
            &repo,
            "src/main.rs",
            &[] as &[&std::path::Path],
            false
        ),
        0
    );
    assert_eq!(
        untracked_lines_with(
            &t.root.join("gone"),
            &t.root.join("gone"),
            "a.txt",
            &[] as &[&std::path::Path],
            false
        ),
        0
    );
}

#[test]
fn git_parse_handles_branch_headers_renames_and_truncated_porcelain() {
    let t = tree();
    let repo = t.root.join("proj");
    let r = roots(&t);
    let top_refused = [RefusedEntry::from_existing(repo.clone())];
    let specs = git_pathspecs_with(&repo, &top_refused, false);
    assert!(!specs.iter().any(|s| s == ":(top,exclude,literal)"));

    assert_eq!(
        parse_branch_headers(
            b"# branch.oid (initial)\0# branch.head (detached)\0# branch.ab +3 -1\0"
        ),
        (None, true, 3, 1, false)
    );
    assert_eq!(
        parse_branch_headers(b"# branch.head bad_\xff\0# branch.ab bad_\xff\0"),
        (None, false, 0, 0, true)
    );
    assert_eq!(walk_entries(b"1 .M N...\0")[0].2, b"");

    let counts = numstat_counts_bytes(
        b"malformed\x001\t2\t\x00.env\x00safe.txt\x003\t1\t\x00bad_\xff\x00ok.txt\x004\t5\t\x00old.txt\x00new.txt\x00",
        &repo,
        false,
        &r.refused,
    );
    assert_eq!(counts, (4, 5));

    let raw = b"2 R. N... 1 2 3 a b R100 safe.rs\0.env\x002 R. N... 1 2 3 a b R100 ok.rs\0orig_\xff.rs\x002 R. N... 1 2 3 a b R100 dst.rs\0src.rs\x00";
    let entries = filter_status_entries(raw, &repo, false, &r.refused);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].2, "dst.rs");
}
