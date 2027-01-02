// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// A stand-in `git` that, like git before 2.45, rejects `--no-lazy-fetch`,
/// records each call in `log` and runs the real git after `prelude`.
#[cfg(unix)]
fn git_without_flag(dir: &Path, prelude: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let git = dir.join("git");
    let log = dir.join("calls.log");
    write_script(
        &git,
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --no-lazy-fetch ] && exit 129\n{prelude}exec git \"$@\"\n",
            log.display()
        ),
    );
    (git, log)
}

#[cfg(unix)]
#[test]
fn lazy_fetch_probes_drop_parent_configuration() {
    const CHILD: &str = "HERMES_TEST_LAZY_FETCH_PROBE";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git::tests::lazy_fetch_probes_drop_parent_configuration",
            ])
            .env(CHILD, "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "alias.invalid")
            .env("GIT_CONFIG_VALUE_0", "canary")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (git, _) = git_without_flag(
        dir.path(),
        "test -z \"$GIT_CONFIG_COUNT$HERMES_TEST_LAZY_FETCH_PROBE\" || exit 1\n",
    );
    assert_eq!(
        probe_lazy_fetch_guard(git.as_os_str()),
        Some(LazyFetchGuard::NoLazyFetchEnv)
    );
}

/// Ubuntu 24.04's git reports 2.43.0, has no `--no-lazy-fetch` and honours
/// `GIT_NO_LAZY_FETCH`: the probe measures that once per process.
#[cfg(unix)]
#[test]
fn a_git_that_honours_the_variable_without_the_flag_is_measured_once() {
    let dir = tempfile::tempdir().unwrap();
    let (git, log) = git_without_flag(dir.path(), "");
    for _ in 0..2 {
        assert_eq!(
            probe_lazy_fetch_guard(git.as_os_str()),
            Some(LazyFetchGuard::NoLazyFetchEnv)
        );
    }
    let calls = std::fs::read_to_string(log).unwrap();
    assert_eq!(calls.lines().filter(|l| l.contains(" clone ")).count(), 1);
}

/// A git that ignores the variable fetches the missing blob, so it keeps the
/// guard that refuses a promisor remote.
#[cfg(unix)]
#[test]
fn a_git_that_ignores_the_variable_keeps_the_promisor_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (git, _) = git_without_flag(dir.path(), "unset GIT_NO_LAZY_FETCH\n");
    assert_eq!(
        probe_lazy_fetch_guard(git.as_os_str()),
        Some(LazyFetchGuard::NoPromisorRemote)
    );
}

/// A git older than 2.39.1 gets no guard and is not measured.
#[cfg(unix)]
#[test]
fn a_git_before_2_39_1_gets_no_guard_without_a_probe() {
    let dir = tempfile::tempdir().unwrap();
    let (git, log) = git_without_flag(dir.path(), "echo 'git version 2.30.0'; exit 0\n");
    assert_eq!(probe_lazy_fetch_guard(git.as_os_str()), None);
    let calls = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        ["--no-lazy-fetch version", "version"]
    );
}

/// A temporary directory that cannot be made reads as unmeasured.
#[test]
fn an_unusable_temp_dir_reads_as_not_honoured() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(!honours_no_lazy_fetch_env(
        std::ffi::OsStr::new("git"),
        &missing,
        GIT_SNAPSHOT_TIMEOUT
    ));
}

/// A git that cannot run reads as not honoured.
#[test]
fn a_git_that_cannot_run_reads_as_not_honoured() {
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join("no-such-git");
    assert!(!honours_no_lazy_fetch_env(
        git.as_os_str(),
        dir.path(),
        GIT_SNAPSHOT_TIMEOUT
    ));
}

/// The real git, which honours the variable from 2.45.1 on or through a
/// backport, measures as honouring it. Each git command gets a minute: on a
/// loaded machine one can run past the snapshot's limit, which would read as
/// not honoured.
#[test]
fn the_installed_git_is_measured_from_a_partial_clone() {
    let dir = tempfile::tempdir().unwrap();
    let honoured = honours_no_lazy_fetch_env(
        std::ffi::OsStr::new("git"),
        dir.path(),
        Duration::from_secs(60),
    );
    if lazy_fetch_guard() == Some(LazyFetchGuard::Flag) {
        assert!(honoured);
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// With the measured guard a partial clone keeps its snapshot, and git runs
/// with `GIT_NO_LAZY_FETCH` set.
#[test]
fn a_promisor_remote_keeps_its_snapshot_under_the_measured_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    git(&repo, &["config", "remote.origin.promisor", "true"]);
    git(&repo, &["config", "extensions.partialClone", "origin"]);
    assert!(workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_none());
    let command = workspace_git(&repo, LazyFetchGuard::NoLazyFetchEnv)
        .unwrap()
        .0;
    assert!(command
        .get_envs()
        .any(|(key, value)| key == "GIT_NO_LAZY_FETCH" && value == Some("1".as_ref())));
    assert!(!command.get_args().any(|arg| arg == "--no-lazy-fetch"));
}

fn write_cross_platform_git_stub(
    dir: &Path,
    name: &str,
    unix_body: &str,
    win_body: &str,
) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = unix_body;
        let path = dir.join(format!("{name}.cmd"));
        std::fs::write(&path, win_body).unwrap();
        path
    }
    #[cfg(unix)]
    {
        let _ = win_body;
        let path = dir.join(name);
        write_script(&path, unix_body);
        path
    }
}

fn count_log_lines(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

#[test]
fn probe_lazy_fetch_guard_caches_flag_per_stub_path() {
    let dir_a = tempfile::tempdir().unwrap();
    let log_a = dir_a.path().join("calls.log");
    let stub_a = write_cross_platform_git_stub(
        dir_a.path(),
        "git-flag-a",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --no-lazy-fetch ] && echo 'git version 2.47.0' && exit 0\nexit 1\n",
            log_a.display()
        ),
        "@echo off\r\n>>\"%~dp0calls.log\" echo %*\r\nif \"%~1\"==\"--no-lazy-fetch\" (\r\n  echo git version 2.47.0\r\n  exit /b 0\r\n)\r\nexit /b 1\r\n",
    );
    for _ in 0..3 {
        assert_eq!(
            probe_lazy_fetch_guard(stub_a.as_os_str()),
            Some(LazyFetchGuard::Flag)
        );
    }
    assert_eq!(count_log_lines(&log_a), 1);

    // A distinct stub path probes independently rather than colliding with stub_a.
    let dir_b = tempfile::tempdir().unwrap();
    let log_b = dir_b.path().join("calls.log");
    let stub_b = write_cross_platform_git_stub(
        dir_b.path(),
        "git-flag-b",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --no-lazy-fetch ] && echo 'git version 2.47.0' && exit 0\nexit 1\n",
            log_b.display()
        ),
        "@echo off\r\n>>\"%~dp0calls.log\" echo %*\r\nif \"%~1\"==\"--no-lazy-fetch\" (\r\n  echo git version 2.47.0\r\n  exit /b 0\r\n)\r\nexit /b 1\r\n",
    );
    assert_eq!(
        probe_lazy_fetch_guard(stub_b.as_os_str()),
        Some(LazyFetchGuard::Flag)
    );
    assert_eq!(count_log_lines(&log_b), 1);
}

#[test]
fn probe_lazy_fetch_guard_retries_failed_probes_and_caches_once_succeeded() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let ready = dir.path().join("ready.flag");
    let stub = write_cross_platform_git_stub(
        dir.path(),
        "git-retry",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ -f '{}' ] || exit 1\necho 'git version 2.47.0'\nexit 0\n",
            log.display(),
            ready.display()
        ),
        "@echo off\r\n>>\"%~dp0calls.log\" echo %*\r\nif not exist \"%~dp0ready.flag\" exit /b 1\r\necho git version 2.47.0\r\nexit /b 0\r\n",
    );

    assert_eq!(probe_lazy_fetch_guard(stub.as_os_str()), None);
    let after_first_fail = count_log_lines(&log);
    assert_eq!(after_first_fail, 2);

    assert_eq!(probe_lazy_fetch_guard(stub.as_os_str()), None);
    let after_second_fail = count_log_lines(&log);
    assert_eq!(after_second_fail, 4);

    std::fs::write(&ready, "ok").unwrap();
    assert_eq!(
        probe_lazy_fetch_guard(stub.as_os_str()),
        Some(LazyFetchGuard::Flag)
    );
    let after_success = count_log_lines(&log);
    assert_eq!(after_success, 5);

    assert_eq!(
        probe_lazy_fetch_guard(stub.as_os_str()),
        Some(LazyFetchGuard::Flag)
    );
    assert_eq!(count_log_lines(&log), after_success);
}

#[test]
fn probe_lazy_fetch_guard_rejects_old_version_and_caches_no_promisor_remote() {
    let old_dir = tempfile::tempdir().unwrap();
    let old_stub = write_cross_platform_git_stub(
        old_dir.path(),
        "git-too-old",
        "#!/bin/sh\n[ \"$1\" = --no-lazy-fetch ] && exit 1\necho 'git version 2.39.0'\n",
        "@echo off\r\nif \"%~1\"==\"--no-lazy-fetch\" exit /b 1\r\necho git version 2.39.0\r\n",
    );
    assert_eq!(probe_lazy_fetch_guard(old_stub.as_os_str()), None);

    let no_env_dir = tempfile::tempdir().unwrap();
    let no_env_log = no_env_dir.path().join("calls.log");
    let no_env_stub = write_cross_platform_git_stub(
        no_env_dir.path(),
        "git-no-env",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = version ]; then echo 'git version 2.44.0'; exit 0; fi\nexit 1\n",
            no_env_log.display()
        ),
        "@echo off\r\n>>\"%~dp0calls.log\" echo %*\r\nif \"%~1\"==\"version\" (\r\n  echo git version 2.44.0\r\n  exit /b 0\r\n)\r\nexit /b 1\r\n",
    );
    assert_eq!(
        probe_lazy_fetch_guard(no_env_stub.as_os_str()),
        Some(LazyFetchGuard::NoPromisorRemote)
    );
    let calls_after_probe = count_log_lines(&no_env_log);
    assert_eq!(
        probe_lazy_fetch_guard(no_env_stub.as_os_str()),
        Some(LazyFetchGuard::NoPromisorRemote)
    );
    assert_eq!(count_log_lines(&no_env_log), calls_after_probe);
}

#[test]
fn probe_lazy_fetch_guard_caches_no_lazy_fetch_env_fallback_cross_platform() {
    if lazy_fetch_guard() != Some(LazyFetchGuard::Flag) {
        return;
    }
    let env_dir = tempfile::tempdir().unwrap();
    let env_log = env_dir.path().join("calls.log");
    let env_stub = write_cross_platform_git_stub(
        env_dir.path(),
        "git-env-only",
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --no-lazy-fetch ] && exit 129\nexec git \"$@\"\n",
            env_log.display()
        ),
        "@echo off\r\n>>\"%~dp0calls.log\" echo %*\r\nif \"%~1\"==\"--no-lazy-fetch\" exit /b 129\r\ngit %*\r\nexit /b %ERRORLEVEL%\r\n",
    );
    assert_eq!(
        probe_lazy_fetch_guard(env_stub.as_os_str()),
        Some(LazyFetchGuard::NoLazyFetchEnv)
    );
    let calls_after_env = count_log_lines(&env_log);
    assert_eq!(
        probe_lazy_fetch_guard(env_stub.as_os_str()),
        Some(LazyFetchGuard::NoLazyFetchEnv)
    );
    assert_eq!(count_log_lines(&env_log), calls_after_env);
}
