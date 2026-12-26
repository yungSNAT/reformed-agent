// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Cross-platform environment scrubbing tests for checkpoint subprocesses.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hermes_core::subprocess::CommandNoWindowExt;

use super::super::limits::{
    apply_scrubbed_subprocess_env, empty_hooks_dir, filter_scrubbed_env, hardened_git_cmd,
    is_allowed_subprocess_env_key, run_git_bounded, MAX_META_STDOUT_BYTES,
};
use super::super::tests::init_repo;
use super::super::{
    capture_checkpoint, diff_checkpoints, restore_checkpoint, CheckpointDiffEntry,
    CheckpointLimits, DiffStatus,
};
use crate::test_env::{run_isolated_test, with_env};

const SECRET_KEYS: [&str; 4] = [
    "OPENAI_API_KEY",
    "GH_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
    "LC_SERVICE_TOKEN",
];

const MIXED_ENV_FIXTURE: [(&str, &str); 28] = [
    ("PATH", "/usr/bin"),
    ("HOME", "/tmp/home"),
    ("USERPROFILE", "C:\\Profiles\\demo"),
    ("SYSTEMROOT", "C:\\Windows"),
    ("windir", "C:\\Windows"),
    ("PATHEXT", ".COM;.EXE"),
    ("ComSpec", "C:\\Windows\\System32\\cmd.exe"),
    ("TEMP", "/tmp"),
    ("TMP", "/tmp"),
    ("TMPDIR", "/tmp"),
    ("LANG", "C.UTF-8"),
    ("LC_ALL", "C"),
    ("LC_CTYPE", "C.UTF-8"),
    ("lc_messages", "C"),
    ("LC_SERVICE_TOKEN", "synthetic-marker"),
    ("LC_", "empty-suffix"),
    ("éé", "non-ascii-key"),
    ("OPENAI_API_KEY", "marker-a"),
    ("ANTHROPIC_API_KEY", "marker-b"),
    ("GH_TOKEN", "marker-c"),
    ("GITHUB_TOKEN", "marker-d"),
    ("AWS_SECRET_ACCESS_KEY", "marker-e"),
    ("AWS_ACCESS_KEY_ID", "marker-f"),
    ("HERMES_GATEWAY_TOKEN", "marker-g"),
    ("OP_SERVICE_ACCOUNT_TOKEN", "marker-h"),
    ("GIT_DIR", "/tmp/poison-git"),
    ("GIT_SSH_COMMAND", "false"),
    ("LD_PRELOAD", "/tmp/evil.so"),
];

fn with_poisoned_env<T>(extra: &[(&str, Option<&Path>)], check: impl FnOnce() -> T) -> T {
    let mut vars: Vec<(&str, Option<&Path>)> = vec![
        ("OPENAI_API_KEY", Some(Path::new("canary-oai-1"))),
        ("GH_TOKEN", Some(Path::new("canary-gh-2"))),
        ("AWS_SECRET_ACCESS_KEY", Some(Path::new("canary-aws-3"))),
        ("LC_ALL", Some(Path::new("C"))),
    ];
    vars.extend_from_slice(extra);
    with_env(&vars, check)
}

fn env_contains_key_ci(pairs: &[(String, String)], needle: &str) -> bool {
    pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case(needle))
}

fn parse_env_output_lines(stdout: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| {
            line.trim_end_matches('\r')
                .split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

fn build_env_probe_cmd() -> Command {
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "set"]);
        cmd
    };
    #[cfg(unix)]
    let mut cmd = Command::new("env");
    apply_scrubbed_subprocess_env(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .suppress_windows_console();
    cmd
}

fn assert_spawned_subprocess_strips_secrets() {
    let cmd = build_env_probe_cmd();
    let deadline = Instant::now() + Duration::from_secs(15);
    let out = run_git_bounded(cmd, None, deadline, MAX_META_STDOUT_BYTES)
        .expect("spawned env probe must run");
    assert!(out.status.success(), "env probe must exit zero");
    let stdout_text = String::from_utf8_lossy(&out.stdout);
    for canary in ["canary-oai-1", "canary-gh-2", "canary-aws-3"] {
        assert!(!stdout_text.contains(canary), "secret value leaked");
    }
    let pairs = parse_env_output_lines(&out.stdout);
    for secret in SECRET_KEYS {
        assert!(!env_contains_key_ci(&pairs, secret), "secret key leaked");
    }
    assert!(env_contains_key_ci(&pairs, "LC_ALL"), "LC_ALL preserved");
    assert!(env_contains_key_ci(&pairs, "PATH"), "PATH preserved");
}

/// Git, pager, editor, preload and proxy variables set in the parent before a
/// hardened Git call; each value carries the `poison` marker. Git exports its
/// own `GIT_EXEC_PATH` and `GIT_CONFIG_PARAMETERS`, so those are poisoned
/// separately and checked by value only.
#[cfg(unix)]
const POISONED_GIT_ENV: [(&str, &str); 8] = [
    ("GIT_PAGER", "poison-git-pager"),
    ("PAGER", "poison-pager"),
    ("GIT_EDITOR", "poison-git-editor"),
    ("EDITOR", "poison-editor"),
    ("LD_PRELOAD", "poison-preload.so"),
    ("HTTPS_PROXY", "http://poison-proxy.invalid:9"),
    ("http_proxy", "http://poison-proxy.invalid:9"),
    ("ALL_PROXY", "http://poison-proxy.invalid:9"),
];

/// Spawns a hardened Git command whose alias runs `env`, then checks the
/// environment Git's child actually received.
#[cfg(unix)]
fn assert_git_child_env_scrubbed(repo_path: &Path) {
    let hooks = empty_hooks_dir().expect("create hooks dir");
    let fake_idx = repo_path.join("tmp.index");
    let mut cmd = hardened_git_cmd(repo_path, hooks.path(), Some(&fake_idx))
        .expect("build hardened git command");
    let set_by_cmd: Vec<OsString> = cmd.get_envs().map(|(k, _)| k.to_owned()).collect();
    cmd.args(["-c", "alias.envdump=!env", "envdump"]);
    let deadline = Instant::now() + Duration::from_secs(15);
    let out = run_git_bounded(cmd, None, deadline, MAX_META_STDOUT_BYTES)
        .expect("git env probe must run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "git env probe must exit zero: {stderr}"
    );
    let child = parse_env_output_lines(&out.stdout);
    let parent: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    for (key, value) in &child {
        let inherited = parent.iter().any(|(k, v)| k == key && v == value);
        let set_here = set_by_cmd.iter().any(|k| k.as_os_str() == key.as_str());
        let allowed = set_here || is_allowed_subprocess_env_key(key);
        assert!(!inherited || allowed, "git child inherited {key}");
    }
    for key in POISONED_GIT_ENV
        .map(|(k, _)| k)
        .iter()
        .chain(&SECRET_KEYS)
        .chain(&["GIT_DIR"])
    {
        assert!(
            !env_contains_key_ci(&child, key),
            "git child inherited {key}"
        );
    }
}

/// Git's `--no-lazy-fetch` flag exports the variable itself, so the child's
/// environment cannot show whether the command set it; check the command.
#[test]
fn hardened_git_cmd_sets_no_lazy_fetch_env() {
    let repo = init_repo();
    let hooks = empty_hooks_dir().expect("create hooks dir");
    let cmd =
        hardened_git_cmd(repo.path(), hooks.path(), None).expect("build hardened git command");
    let set = cmd
        .get_envs()
        .any(|(k, v)| k == "GIT_NO_LAZY_FETCH" && v == Some(OsStr::new("1")));
    assert!(set, "every hardened git call sets GIT_NO_LAZY_FETCH=1");
}

fn assert_checkpoint_workflow_succeeds(repo_path: &Path) {
    let limits = CheckpointLimits::default();
    std::fs::write(repo_path.join("a.txt"), "before-env-scrub\n").expect("write v1");
    let cp1 = capture_checkpoint(repo_path, "env-sess", "t1", &[], &limits)
        .expect("capture cp1 under poisoned env");
    std::fs::write(repo_path.join("a.txt"), "after-env-scrub\n").expect("write v2");
    let cp2 = capture_checkpoint(repo_path, "env-sess", "t2", &[], &limits)
        .expect("capture cp2 under poisoned env");
    let diff = diff_checkpoints(repo_path, &cp1.ref_name, &cp2.ref_name, &limits)
        .expect("diff checkpoints under poisoned env");
    let expected_diff = vec![CheckpointDiffEntry {
        path: "a.txt".to_owned(),
        status: DiffStatus::Modified,
    }];
    assert_eq!(diff, expected_diff, "diff reports modified a.txt");
    restore_checkpoint(repo_path, &cp1, Some(&cp2.tree_oid), None, &limits)
        .expect("restore cp1 under poisoned env");
    let restored = std::fs::read_to_string(repo_path.join("a.txt")).expect("read a.txt");
    assert_eq!(restored, "before-env-scrub\n", "restored matches cp1");
}

#[test]
fn scrubbed_env_keeps_allowlist_and_strips_parent_secrets() {
    let mut input: Vec<(OsString, OsString)> = MIXED_ENV_FIXTURE
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        input.push((OsString::from_vec(vec![0xff, 0xfe]), OsString::from("bad")));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        input.push((OsString::from_wide(&[0xd800]), OsString::from("bad")));
    }
    let kept: Vec<(String, String)> = filter_scrubbed_env(input)
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();

    assert_eq!(
        kept.len(),
        if cfg!(windows) { 14 } else { 11 },
        "only allowlisted keys remain"
    );
    assert!(is_allowed_subprocess_env_key("HOME"));
    assert_eq!(is_allowed_subprocess_env_key("home"), cfg!(windows));
    assert!(is_allowed_subprocess_env_key("LC_ALL"));
    assert!(!is_allowed_subprocess_env_key("LC_"), "bare LC_ rejected");
    for secret in SECRET_KEYS {
        assert!(!is_allowed_subprocess_env_key(secret), "secret blocked");
        assert!(!env_contains_key_ci(&kept, secret), "secret stripped");
    }
    assert!(!env_contains_key_ci(&kept, "GIT_DIR"), "GIT_DIR stripped");
    assert!(env_contains_key_ci(&kept, "PATH"), "PATH preserved");
    assert!(env_contains_key_ci(&kept, "SYSTEMROOT"), "SystemRoot kept");
    assert!(env_contains_key_ci(&kept, "LC_ALL"), "LC_ALL preserved");
}

#[test]
fn isolated_spawned_subprocess_strips_parent_secrets() {
    if run_isolated_test(
        module_path!(),
        "isolated_spawned_subprocess_strips_parent_secrets",
    ) {
        return;
    }
    with_poisoned_env(&[], assert_spawned_subprocess_strips_secrets);
}

#[test]
fn isolated_hardened_git_cmd_and_checkpoint_workflow_scrub_env() {
    if run_isolated_test(
        module_path!(),
        "isolated_hardened_git_cmd_and_checkpoint_workflow_scrub_env",
    ) {
        return;
    }
    let repo = init_repo();
    let poison_git_dir = repo.path().join("missing-poison-git-dir");
    let path = std::env::var_os("PATH").expect("PATH");
    let allowed = std::env::join_paths(
        std::env::split_paths(&path).chain([repo.path().join("canary-poison-bin")]),
    )
    .expect("test path");
    let bad_cfg = Path::new("'core.hooksPath=/tmp/poison-hooks'");
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut extra = vec![
        ("PATH", Some(Path::new(&allowed))),
        ("GIT_DIR", Some(poison_git_dir.as_path())),
        ("GIT_CONFIG_PARAMETERS", Some(bad_cfg)),
        ("GIT_EXEC_PATH", Some(Path::new("/tmp/poison-exec-path"))),
    ];
    #[cfg(unix)]
    extra.extend(POISONED_GIT_ENV.map(|(k, v)| (k, Some(Path::new(v)))));
    with_poisoned_env(&extra, || {
        #[cfg(unix)]
        assert_git_child_env_scrubbed(repo.path());
        assert_checkpoint_workflow_succeeds(repo.path());
    });
}
