// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use hermes_core::git::{lazy_fetch_guard, workspace_git, GitRead, LazyFetchGuard};

use super::build_coding_workspace_block;
use super::snapshot_cache::{
    cached_git_snapshot_lines, cached_lazy_fetch_guard, derive_log_command, parse_status_output,
};
use super::snapshot_fingerprint::compute_git_fingerprint;
use crate::memory_plugins::config_io::{tests::EnvGuard, TEST_ENV_LOCK};

fn run_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} failed: {output:?}");
}

fn init_repo(repo: &Path) {
    fs::create_dir_all(repo).expect("mkdir");
    run_git(repo, &["init", "-q"]);
    fs::write(repo.join("README.md"), "test").expect("write README");
    run_git(repo, &["add", "README.md"]);
    run_git(repo, &["commit", "-qm", "init commit"]);
}

#[test]
fn cached_lazy_fetch_guard_and_derive_log_command_match_workspace_git() {
    assert_eq!(cached_lazy_fetch_guard(), lazy_fetch_guard());

    let tmp = tempfile::tempdir().expect("tempdir");
    init_repo(tmp.path());
    let guard = LazyFetchGuard::NoPromisorRemote;
    let status_cmd = workspace_git(tmp.path(), guard)
        .expect("status git")
        .command(GitRead::Status);
    let derived = derive_log_command(&status_cmd).expect("derived log cmd");
    let mut expected = workspace_git(tmp.path(), guard)
        .expect("log git")
        .command(GitRead::Log);
    expected.args(["-1", "--oneline"]);

    assert_eq!(derived.get_program(), expected.get_program());
    assert_eq!(
        derived.get_args().collect::<Vec<_>>(),
        expected.get_args().collect::<Vec<_>>()
    );
    assert_eq!(
        derived.get_envs().collect::<Vec<_>>(),
        expected.get_envs().collect::<Vec<_>>()
    );
    assert!(derive_log_command(&Command::new("git")).is_none());
}

#[test]
fn snapshot_cache_invalidates_on_racy_edit_nested_edit_and_untracked() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join("sub")).expect("sub");
    fs::write(repo.join("sub").join("nested.txt"), "v1").expect("nested");
    run_git(&repo, &["add", "sub/nested.txt"]);
    run_git(&repo, &["commit", "-qm", "add nested"]);

    let clean_1 = build_coding_workspace_block(&repo).expect("block 1");
    let clean_2 = build_coding_workspace_block(&repo).expect("block 2");
    assert_eq!(clean_1, clean_2);
    assert!(clean_1.contains("Status: clean"));

    // Same-length rapid racy-mtime edit invalidates immediately.
    fs::write(repo.join("README.md"), "best").expect("edit README");
    let modified = build_coding_workspace_block(&repo).expect("modified");
    assert!(modified.contains("Status: modified=1"), "{modified}");

    // Nested file same-length edit invalidates immediately.
    fs::write(repo.join("sub").join("nested.txt"), "v2").expect("edit nested");
    let modified_2 = build_coding_workspace_block(&repo).expect("modified 2");
    assert!(modified_2.contains("Status: modified=2"), "{modified_2}");

    // Untracked file invalidates immediately.
    fs::write(repo.join("extra.txt"), "hello").expect("untracked");
    let untracked = build_coding_workspace_block(&repo).expect("untracked");
    assert!(untracked.contains("untracked=1"), "{untracked}");
}

#[test]
fn snapshot_cache_invalidates_on_stage_commit_branch_switch_and_delete() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let _ = build_coding_workspace_block(&repo).expect("initial");

    fs::write(repo.join("extra.txt"), "hello").expect("write extra");
    run_git(&repo, &["add", "extra.txt"]);
    let staged = build_coding_workspace_block(&repo).expect("staged");
    assert!(staged.contains("Status: staged=1"), "{staged}");

    run_git(&repo, &["commit", "-qm", "second commit"]);
    let committed = build_coding_workspace_block(&repo).expect("committed");
    assert!(committed.contains("Status: clean"), "{committed}");
    assert!(committed.contains("second commit"), "{committed}");

    run_git(&repo, &["checkout", "-qb", "feature-cache"]);
    let switched = build_coding_workspace_block(&repo).expect("switched");
    assert!(switched.contains("Branch: feature-cache"), "{switched}");

    fs::remove_file(repo.join("extra.txt")).expect("delete tracked");
    let deleted = build_coding_workspace_block(&repo).expect("deleted");
    assert!(deleted.contains("Status: modified=1"), "{deleted}");
}

#[test]
fn snapshot_cache_handles_worktrees_includes_env_overrides_and_guards() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let main_repo = tmp.path().join("main");
    let worktree = tmp.path().join("wt");
    init_repo(&main_repo);
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            worktree.to_str().unwrap(),
        ],
    );

    let wt1 = build_coding_workspace_block(&worktree).expect("wt 1");
    let wt2 = build_coding_workspace_block(&worktree).expect("wt 2");
    assert_eq!(wt1, wt2);
    assert!(wt1.contains("Branch: wt-branch"), "{wt1}");
    fs::write(worktree.join("README.md"), "wt!!").expect("wt edit");
    let wt3 = build_coding_workspace_block(&worktree).expect("wt 3");
    assert!(wt3.contains("Status: modified=1"), "{wt3}");

    let future = SystemTime::now() + Duration::from_secs(10);
    let fp_flag = compute_git_fingerprint(&main_repo, LazyFetchGuard::Flag, future).unwrap();
    let fp_env =
        compute_git_fingerprint(&main_repo, LazyFetchGuard::NoLazyFetchEnv, future).unwrap();
    assert_ne!(fp_flag, fp_env);

    {
        let _env = EnvGuard::set("GIT_CONFIG_NOSYSTEM", "1");
        assert!(compute_git_fingerprint(&main_repo, LazyFetchGuard::Flag, future).is_none());
        assert!(cached_git_snapshot_lines(&main_repo, LazyFetchGuard::Flag).is_some());
    }

    let inc = tmp.path().join("extra.config");
    fs::write(&inc, "[core]\n\tautocrlf = false\n").expect("write inc");
    run_git(
        &main_repo,
        &["config", "include.path", inc.to_str().unwrap()],
    );
    assert!(compute_git_fingerprint(&main_repo, LazyFetchGuard::Flag, future).is_none());
}

#[test]
fn shallow_mode_handles_large_repos_and_dirty_path_invalidation() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let big = tmp.path().join("big_repo");
    init_repo(&big);
    let sub = big.join("items");
    fs::create_dir_all(&sub).expect("items");
    for idx in 0..135 {
        fs::write(sub.join(format!("f{idx:03}.txt")), "x").expect("write item");
    }
    run_git(&big, &["add", "."]);
    run_git(&big, &["commit", "-qm", "bulk"]);

    let fp = compute_git_fingerprint(&big, LazyFetchGuard::Flag, SystemTime::now()).unwrap();
    assert!(!fp.full_worktree);

    let b1 = build_coding_workspace_block(&big).expect("big 1");
    let b2 = build_coding_workspace_block(&big).expect("big 2");
    assert_eq!(b1, b2);
    assert!(b1.contains("Status: clean"), "{b1}");

    fs::write(big.join("README.md"), "big!").expect("edit big root");
    let b3 = build_coding_workspace_block(&big).expect("big 3");
    assert!(b3.contains("Status: modified=1"), "{b3}");

    // Put a nested tracked file in dirty_paths (via commit refresh), then restore it without
    // touching `.git/index` or root; shallow cache must invalidate via dirty_paths digest.
    fs::write(sub.join("f001.txt"), "y").expect("edit nested dirty");
    run_git(&big, &["commit", "--allow-empty", "-qm", "refresh"]);
    let b4 = build_coding_workspace_block(&big).expect("big 4");
    assert!(b4.contains("Status: modified=2"), "{b4}");
    fs::write(sub.join("f001.txt"), "x").expect("restore nested dirty");
    let b5 = build_coding_workspace_block(&big).expect("big 5");
    assert!(b5.contains("Status: modified=1"), "{b5}");
}

#[test]
fn snapshot_cache_handles_deep_nesting_oversized_and_detached_head() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");

    let deep = tmp.path().join("deep_repo");
    init_repo(&deep);
    let mut cur = deep.clone();
    for i in 0..18 {
        cur = cur.join(format!("d{i}"));
    }
    fs::create_dir_all(&cur).expect("deep");
    assert!(
        !compute_git_fingerprint(&deep, LazyFetchGuard::Flag, SystemTime::now())
            .unwrap()
            .full_worktree
    );

    let huge = tmp.path().join("huge_repo");
    init_repo(&huge);
    fs::write(huge.join("blob.bin"), vec![b'z'; 4 * 1024 * 1024 + 16]).expect("huge");
    assert!(compute_git_fingerprint(&huge, LazyFetchGuard::Flag, SystemTime::now()).is_none());
    fs::remove_file(huge.join("blob.bin")).expect("rm huge");
    fs::write(huge.join(".gitignore"), vec![b'a'; 4 * 1024 * 1024 + 16]).expect("huge ignore");
    assert!(compute_git_fingerprint(&huge, LazyFetchGuard::Flag, SystemTime::now()).is_none());
    fs::remove_file(huge.join(".gitignore")).expect("rm ignore");
    let huge_cfg = format!("# {}\n", "x".repeat(70 * 1024));
    fs::write(huge.join(".git").join("config"), huge_cfg).expect("huge cfg");
    assert!(compute_git_fingerprint(&huge, LazyFetchGuard::Flag, SystemTime::now()).is_none());

    let detached = tmp.path().join("detached_repo");
    init_repo(&detached);
    run_git(&detached, &["checkout", "-q", "--detach", "HEAD"]);
    for idx in 0..132 {
        fs::write(detached.join(format!("root_{idx:03}.txt")), "r").expect("root item");
    }
    let fp_det =
        compute_git_fingerprint(&detached, LazyFetchGuard::Flag, SystemTime::now()).unwrap();
    assert!(!fp_det.full_worktree);
}

#[test]
fn snapshot_cache_handles_symlinks_and_status_parser_edge_cases() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");

    let sym_repo = tmp.path().join("sym_repo");
    init_repo(&sym_repo);
    #[cfg(windows)]
    let _ =
        std::os::windows::fs::symlink_file(sym_repo.join("README.md"), sym_repo.join("link.md"));
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(sym_repo.join("README.md"), sym_repo.join("link.md"));
    assert!(compute_git_fingerprint(&sym_repo, LazyFetchGuard::Flag, SystemTime::now()).is_some());

    let ok_status = Command::new("git").arg("version").status().expect("ok");
    let fail_status = Command::new("git")
        .arg("not-a-valid-subcmd")
        .status()
        .expect("fail");
    let sample = std::process::Output {
        status: ok_status,
        stdout:
            b"## main\nR  old.txt -> \"new name.txt\"\nUU conflict.txt\n?? u.txt\n M m.txt\nx\n"
                .to_vec(),
        stderr: Vec::new(),
    };
    let (parsed_lines, dirty) = parse_status_output(&sample).expect("parsed");
    assert!(parsed_lines.iter().any(|l| l.contains("conflicts=1")));
    assert!(dirty.iter().any(|p| p == Path::new("new name.txt")));
    let failed = std::process::Output {
        status: fail_status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert!(parse_status_output(&failed).is_none());
}

#[test]
fn snapshot_cache_lru_promotion_and_eviction_work() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    // Two quick repos exercise pos > 0 LRU promotion well within the 2s window.
    let r_a = tmp.path().join("lru_a");
    let r_b = tmp.path().join("lru_b");
    init_repo(&r_a);
    init_repo(&r_b);
    let a1 = cached_git_snapshot_lines(&r_a, LazyFetchGuard::Flag).expect("a1");
    let _ = cached_git_snapshot_lines(&r_b, LazyFetchGuard::Flag).expect("b1");
    let a2 = cached_git_snapshot_lines(&r_a, LazyFetchGuard::Flag).expect("a2");
    assert_eq!(a1, a2);

    // Fill past 16-entry cap so eviction runs cleanly.
    for idx in 0..16 {
        let repo = tmp.path().join(format!("lru_repo_{idx}"));
        init_repo(&repo);
        assert!(cached_git_snapshot_lines(&repo, LazyFetchGuard::Flag).is_some());
    }
}
