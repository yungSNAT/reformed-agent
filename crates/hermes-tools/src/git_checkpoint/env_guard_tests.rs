//! Cross-platform environment scrubbing and Windows `cmd.exe` path tests.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::super::limits::{
    empty_hooks_dir, filter_scrubbed_env, hardened_git_cmd, is_allowed_subprocess_env_key,
    run_git_bounded, MAX_META_STDOUT_BYTES,
};
use super::super::tests::init_repo;
use super::super::{
    capture_checkpoint, diff_checkpoints, restore_checkpoint, CheckpointDiffEntry,
    CheckpointLimits, DiffStatus,
};
use super::{hardened_windows_cmd, resolve_windows_cmd_path};
use crate::test_env::{run_isolated_test, with_env};

const DEFAULT_CMD_PATH: &str = "C:\\Windows\\System32\\cmd.exe";

const SECRET_KEYS: [&str; 3] = ["OPENAI_API_KEY", "GH_TOKEN", "AWS_SECRET_ACCESS_KEY"];

const REJECTED_SYSTEM_ROOTS: [&str; 34] = [
    "",
    "   ",
    " C:\\Windows",
    "C:\\Windows ",
    "Windows",
    ".\\Windows",
    "..\\Windows",
    "relative\\dir",
    "C:Windows",
    "\\Windows",
    "/Windows",
    "C:",
    "C:\\",
    "C:/",
    "D:\\\\",
    "C:\\Windows\\..\\Evil",
    "C:\\..\\Windows",
    "C:\\Windows\\.",
    "C:\\Windows\\\\Sub",
    "\\\\evil\\share\\Windows",
    "//evil/share/Windows",
    "\\\\?\\C:\\Windows",
    "\\\\.\\C:\\Windows",
    "C:\\Win\0dows",
    "C:\\Win\ndows",
    "NUL",
    "C:\\NUL",
    "C:\\Windows\\NUL",
    "C:\\CON",
    "C:\\Windows:stream",
    "C:\\Windows.",
    "C:\\Windows \\Sub",
    "C:\\Win?dows",
    "1:\\Windows",
];

const MIXED_ENV_FIXTURE: [(&str, &str); 27] = [
    ("Path", "/usr/bin"),
    ("HOME", "/tmp/home"),
    ("USERPROFILE", "C:\\Profiles\\demo"),
    ("SystemRoot", "C:\\Windows"),
    ("windir", "C:\\Windows"),
    ("PATHEXT", ".COM;.EXE"),
    ("ComSpec", DEFAULT_CMD_PATH),
    ("TEMP", "/tmp"),
    ("TMP", "/tmp"),
    ("TMPDIR", "/tmp"),
    ("LANG", "C.UTF-8"),
    ("LC_ALL", "C"),
    ("LC_CTYPE", "C.UTF-8"),
    ("lc_messages", "C"),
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

fn collect_cmd_env_keys(cmd: &std::process::Command) -> Vec<(String, Option<String>)> {
    cmd.get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect()
}

fn cmd_has_key_ci(envs: &[(String, Option<String>)], needle: &str) -> bool {
    envs.iter().any(|(k, _)| k.eq_ignore_ascii_case(needle))
}

fn cmd_has_pair_ci(envs: &[(String, Option<String>)], key: &str, val: &str) -> bool {
    envs.iter()
        .any(|(k, v)| k.eq_ignore_ascii_case(key) && v.as_deref() == Some(val))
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

fn build_env_probe_cmd() -> std::process::Command {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").ok();
        let mut cmd = hardened_windows_cmd(root.as_deref());
        cmd.args(["/C", "set"]);
        cmd
    }
    #[cfg(unix)]
    {
        use super::super::limits::apply_scrubbed_subprocess_env;
        use hermes_core::subprocess::CommandNoWindowExt;
        let mut cmd = std::process::Command::new("env");
        apply_scrubbed_subprocess_env(&mut cmd);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .suppress_windows_console();
        cmd
    }
}

fn assert_hardened_windows_cmd_env() {
    let fallback_cmd = hardened_windows_cmd(Some("..\\poisoned"));
    let fallback_prog = fallback_cmd.get_program();
    assert_eq!(fallback_prog, OsStr::new(DEFAULT_CMD_PATH), "fallback");
    let custom_cmd = hardened_windows_cmd(Some("D:\\WinHost"));
    let custom_prog = custom_cmd.get_program();
    let expected_prog = OsStr::new("D:\\WinHost\\System32\\cmd.exe");
    assert_eq!(custom_prog, expected_prog, "custom root resolves");
    let envs = collect_cmd_env_keys(&custom_cmd);
    assert!(cmd_has_pair_ci(&envs, "LC_ALL", "C"), "LC_ALL forwarded");
    for secret in SECRET_KEYS {
        assert!(!cmd_has_key_ci(&envs, secret), "secret not forwarded");
    }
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

fn assert_hardened_git_cmd_env(repo_path: &Path) {
    let hooks = empty_hooks_dir().expect("create hooks dir");
    let fake_idx = repo_path.join("tmp.index");
    let cmd = hardened_git_cmd(repo_path, hooks.path(), Some(&fake_idx))
        .expect("build hardened git command");
    let envs = collect_cmd_env_keys(&cmd);
    let blocked = [
        "OPENAI_API_KEY",
        "GH_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "GIT_DIR",
        "GIT_CONFIG_PARAMETERS",
    ];
    for key in blocked {
        assert!(!cmd_has_key_ci(&envs, key), "blocked env leaked to git");
    }
    assert!(cmd_has_pair_ci(&envs, "GIT_CONFIG_NOSYSTEM", "1"), "nosys");
    assert!(cmd_has_pair_ci(&envs, "GIT_TERMINAL_PROMPT", "0"), "noprm");
    assert!(cmd_has_key_ci(&envs, "GIT_INDEX_FILE"), "index env set");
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
fn resolve_windows_cmd_path_accepts_valid_absolute_system_roots() {
    let cases = [
        ("C:\\Windows", "C:\\Windows\\System32\\cmd.exe"),
        ("D:\\WinNT", "D:\\WinNT\\System32\\cmd.exe"),
        ("D:/Windows/", "D:\\Windows\\System32\\cmd.exe"),
        (
            "E:\\Custom\\WinDir\\",
            "E:\\Custom\\WinDir\\System32\\cmd.exe",
        ),
        ("c:\\windows", "c:\\windows\\System32\\cmd.exe"),
    ];
    for (input, expected) in cases {
        let resolved = resolve_windows_cmd_path(Some(input));
        assert_eq!(resolved, PathBuf::from(expected), "valid root resolves");
    }
}

#[test]
fn resolve_windows_cmd_path_falls_back_on_poisoned_or_relative_values() {
    let fallback = PathBuf::from(DEFAULT_CMD_PATH);
    let absent = resolve_windows_cmd_path(None);
    assert_eq!(absent, fallback, "missing root falls back");
    for bad in REJECTED_SYSTEM_ROOTS {
        let resolved = resolve_windows_cmd_path(Some(bad));
        assert_eq!(resolved, fallback, "unsafe root falls back");
    }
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

    assert_eq!(kept.len(), 14, "only allowlisted keys remain");
    assert!(is_allowed_subprocess_env_key("LC_ALL"), "LC_* allowed");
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
fn isolated_windows_cmd_and_subprocess_strip_parent_secrets() {
    if run_isolated_test(
        module_path!(),
        "isolated_windows_cmd_and_subprocess_strip_parent_secrets",
    ) {
        return;
    }
    with_poisoned_env(&[], || {
        assert_hardened_windows_cmd_env();
        assert_spawned_subprocess_strips_secrets();
    });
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
    let bad_cfg = Path::new("'core.hooksPath=/tmp/bad'");
    let extra = [
        ("GIT_DIR", Some(poison_git_dir.as_path())),
        ("GIT_CONFIG_PARAMETERS", Some(bad_cfg)),
    ];
    with_poisoned_env(&extra, || {
        assert_hardened_git_cmd_env(repo.path());
        assert_checkpoint_workflow_succeeds(repo.path());
    });
}
